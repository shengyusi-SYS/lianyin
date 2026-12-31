//! Local semantic roles, shared by the page and its overlays. Quantization is
//! owned by material-colors; this mapping implements the delivered player skin.
use super::palette::CoverPalette;
use bevy::{
    color::{Luminance, Mix},
    prelude::*,
};
use bevy_flair::prelude::InlineStyle;
use lianyin_share::structs::settings::PlayerLightMode;

pub(crate) fn ordinary_playback_colors(palette: Option<CoverPalette>, ordinary: &ui_widget::UiTheme) -> InlineStyle {
    let dark = ordinary.id() == ui_widget::ThemeId::DarkFlat;
    let palette = palette.filter(|palette| palette.available);
    let (accent, on_accent, icon) = if let Some(palette) = palette {
        let theme = Theme { palette, dark };
        let accent = theme.accent();
        (accent, theme.on_accent(), accent)
    } else {
        use ui_widget::tokens;
        (
            ordinary.color(&tokens::BUTTON_PRIMARY_BG),
            ordinary.color(&tokens::BUTTON_PRIMARY_TEXT),
            ordinary.color(&tokens::TEXT_PRIMARY),
        )
    };
    let accent_color = accent.to_srgba();
    let contrast = if dark { Srgba::WHITE } else { Srgba::BLACK };
    let mut style = InlineStyle::default();
    let wash = accent.with_alpha(if palette.is_none() {
        0.0
    } else if dark {
        0.16
    } else {
        0.20
    });
    for (key, color) in [
        ("--ly-cover-wash", wash),
        ("--ly-accent", accent),
        ("--ly-on-accent", on_accent),
        ("--ly-accent-hover", accent_color.mix(&contrast, 0.12).into()),
        ("--ly-accent-pressed", accent_color.mix(&contrast, 0.24).into()),
        ("--ly-playback-icon", icon),
    ] {
        set_color(&mut style, key, color);
    }
    style
}

fn set_color(style: &mut InlineStyle, key: &'static str, color: Color) {
    let c = color.to_srgba();
    style.set(
        key,
        format!(
            "rgb({:.3} {:.3} {:.3} / {:.4})",
            c.red * 255.0,
            c.green * 255.0,
            c.blue * 255.0,
            c.alpha
        ),
    );
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Theme {
    pub dark: bool,
    palette: CoverPalette,
}

/// Reuse the resolved style for glyph painting, including its contrast adjustment.
#[derive(Component)]
pub(super) struct PlayerTextColors {
    pub accent: LinearRgba,
    pub muted: LinearRgba,
}

impl Theme {
    pub(super) fn for_player(
        palette: CoverPalette,
        mode: PlayerLightMode,
        ordinary: Option<&ui_widget::UiTheme>,
    ) -> Self {
        let dark = match mode {
            PlayerLightMode::Auto if !palette.available => {
                ordinary.is_some_and(|theme| theme.id() == ui_widget::ThemeId::DarkFlat)
            }
            PlayerLightMode::Auto => palette.luminance < 0.47,
            PlayerLightMode::Light => false,
            PlayerLightMode::Dark => true,
        };
        Self { palette, dark }
    }

    fn color(self, saturation: f32, lightness: f32) -> Color {
        let saturation = if self.palette.available { saturation } else { 0.0 };
        Hsla::new(self.palette.hue, saturation, lightness, 1.0).into()
    }

    pub(super) fn paper(self) -> Color {
        let lightness = match (self.dark, self.palette.available) {
            (false, _) => 0.925,
            (true, true) => 0.072,
            (true, false) => 0.11,
        };
        self.color(0.135, lightness)
    }

    pub(super) fn surface(self) -> Color {
        if self.dark {
            self.color(0.155, 0.121)
        } else {
            self.color(0.175, 0.965)
        }
    }

    fn on_accent(self) -> Color {
        self.color(0.08, if self.dark { 0.072 } else { 0.99 })
    }

    // Only a newly applied style needs the iterative accent contrast adjustment.
    fn accent(self) -> Color {
        let Self { palette, dark } = self;
        let accent_s = if palette.chromatic {
            (palette.saturation * 0.92 + 0.06).clamp(0.34, 0.66)
        } else {
            0.08
        };
        let mut accent_l = if dark {
            (palette.lightness * 0.56 + 0.33).clamp(0.6, 0.74)
        } else {
            (palette.lightness * 0.58 + 0.12).clamp(0.29, 0.43)
        };
        let surface_luminance = self.surface().to_linear().luminance();
        for _ in 0..14 {
            let accent_luminance = self.color(accent_s, accent_l).to_linear().luminance();
            let contrast =
                (surface_luminance.max(accent_luminance) + 0.05) / (surface_luminance.min(accent_luminance) + 0.05);
            if contrast >= 4.5 {
                break;
            }
            accent_l = (accent_l + if dark { 0.025 } else { -0.025 }).clamp(0.0, 1.0);
        }
        self.color(accent_s, accent_l)
    }

    pub(super) fn inline(
        self,
        viewport: Vec2,
        scale_percent: u8,
        body_height: Option<f32>,
        ui_scale: f32,
        touch: bool,
    ) -> (InlineStyle, PlayerTextColors) {
        let mut style = InlineStyle::default();
        let semantic = ui_widget::UiTheme::from_id(if self.dark {
            ui_widget::ThemeId::DarkFlat
        } else {
            ui_widget::ThemeId::LightFlat
        });
        let ink = if self.dark {
            self.color(0.11, 0.93)
        } else {
            self.color(0.16, 0.105)
        };
        let muted = if self.dark {
            self.color(0.07, 0.63)
        } else {
            self.color(0.08, 0.4)
        };
        let accent = self.accent();
        // Selected and pressed tracks are tinted over the panel. Resolve both
        // text roles once per palette, never per slot or scroll update.
        let surface = self.surface().to_linear();
        let current = accent.with_alpha(0.11);
        let pressed = ink.with_alpha(0.10);
        let filled = |tint: Color| surface.mix(&tint.to_linear(), tint.alpha()).luminance();
        let background = if self.dark {
            filled(current).max(filled(pressed))
        } else {
            filled(current).min(filled(pressed))
        };
        let target = (background + 0.05) * if self.dark { 4.5 } else { 1. / 4.5 } - 0.05;
        let track_text = |text: Color| {
            let luminance = text.to_linear().luminance();
            if (self.dark && luminance >= target) || (!self.dark && luminance <= target) {
                return text;
            }
            let ink = ink.to_linear();
            let fraction = (target - luminance) / (ink.luminance() - luminance);
            Color::from(text.to_linear().mix(&ink, fraction.clamp(0., 1.)))
        };
        let border = if self.dark {
            self.color(0.16, 0.9).with_alpha(0.26)
        } else {
            self.color(0.18, 0.18).with_alpha(0.24)
        };
        for (key, color) in [
            ("--ly-paper", self.paper()),
            ("--ly-surface", self.surface()),
            ("--ly-ink", ink),
            ("--ly-muted", muted),
            ("--ly-accent", accent),
            ("--ly-accent-soft", current),
            ("--ly-control-pressed", pressed),
            ("--ly-on-accent", self.on_accent()),
            ("--ly-border", border),
            ("--ly-switch-off", muted.mix(&self.surface(), 0.33)),
            ("--ly-danger", semantic.color(&ui_widget::tokens::ZONE_DANGER)),
            ("--ly-warning", semantic.color(&ui_widget::tokens::ZONE_WARNING)),
            ("--ly-input", ink.with_alpha(0.04)),
            ("--ly-input-hover", ink.with_alpha(0.06)),
            ("--ly-track-hover", ink.with_alpha(0.04)),
            ("--ly-track-current", current),
            ("--ly-track-accent", track_text(accent)),
            ("--ly-track-muted", track_text(muted)),
            ("--ly-cmp-soft-hover", pressed),
        ] {
            set_color(&mut style, key, color);
        }
        let metrics = super::layout::ViewportMetrics::new(viewport, scale_percent);
        let composition = viewport * scale_percent as f32 / 100.0;
        let unit = metrics.unit;
        // CSS lengths are before UiScale. The prototype's readability floor,
        // touch targets and breakpoints are in window logical pixels.
        let type_unit = super::layout::ViewportMetrics::new(viewport * ui_scale, scale_percent).type_unit / ui_scale;
        style.set("--player-unit", format!("{unit:.6}px"));
        style.set("--player-type-unit", format!("{type_unit:.6}px"));
        let composition_width = if metrics.narrow { 560.0 } else { 1040.0 };
        style.set("--player-main-width", format!("{:.4}px", composition_width * unit));
        let dock_unit = if touch { unit.max(0.8 / ui_scale) } else { unit };
        let seek_height = if touch {
            (30.0 * dock_unit).max(32.0 / ui_scale)
        } else {
            30.0 * dock_unit
        };
        style.set("--player-dock-unit", format!("{dock_unit:.6}px"));
        style.set("--player-seek-height", format!("{seek_height:.4}px"));
        let target = if touch { 44.0 / ui_scale } else { 0.0 };
        let dock_width = (composition_width * unit).max(if metrics.narrow { 296.0 } else { 552.0 } / ui_scale);
        let dock_width = if touch { dock_width } else { composition_width * unit };
        let available_width = dock_width.min(viewport.x - if metrics.narrow { 34.0 } else { 80.0 } * unit);
        let compact_controls = touch && !metrics.narrow && available_width * ui_scale < 600.0;
        let button = if compact_controls {
            target.min(available_width * 0.086)
        } else {
            target
        };
        style.set("--player-touch-size", format!("{target:.2}px"));
        style.set("--player-dock-width", format!("{dock_width:.2}px"));
        style.set("--player-control-size", format!("{:.2}px", button.max(44.0 * unit)));
        style.set(
            "--player-transport-gap",
            format!("{:.2}px", if compact_controls { 2.0 / ui_scale } else { 14.0 * unit }),
        );
        style.set(
            "--player-controls-gap",
            format!("{:.2}px", if compact_controls { 2.0 / ui_scale } else { 10.0 * unit }),
        );
        // Flair's LetterSpacing parser accepts a length, but not calc().
        style.set("--player-brand-tracking", format!("{:.6}px", 18.0 * 0.16 * type_unit));
        let cover = if metrics.narrow {
            (composition.y * 0.40).min(composition.x * 0.86).min(420.0 * unit)
        } else {
            (composition.y * 0.51).min(composition.x * 0.34).min(560.0 * unit)
        };
        let title = if metrics.narrow {
            (composition.x * 0.075).clamp(26.0 * unit, 40.0 * unit)
        } else {
            (composition.x * 0.045).clamp(44.0 * type_unit, 60.0 * type_unit)
        };
        let available = body_height.unwrap_or(f32::INFINITY);
        let cover = cover.min(available);
        let title = title.min(available * 0.16);
        let compact = available * ui_scale < 330.0;
        let reading = if compact {
            type_unit.min(available * 0.004)
        } else {
            type_unit
        };
        let (margin, padding) = if available * ui_scale < 190.0 {
            (10.0, 6.0)
        } else if compact {
            (16.0, 10.0)
        } else {
            (28.0, 16.0)
        };
        style.set("--player-reading-unit", format!("{reading:.6}px"));
        // The link and the plain format label occupy the same line. In a
        // short landscape window the reading scale can exceed the layout unit.
        let meta_height = (24.0 * unit).max(21.0 * reading);
        style.set("--player-meta-height", format!("{meta_height:.6}px"));
        style.set(
            "--player-artist-limit",
            format!("{:.2}px", reading * if compact { 28.0 } else { 56.0 }),
        );
        style.set("--player-preview-margin", format!("{:.2}px", margin * unit));
        style.set("--player-preview-padding", format!("{:.2}px", padding * unit));
        style.set("--player-cover-size", format!("{cover:.2}px"));
        style.set("--player-title-size", format!("{title:.2}px"));
        style.set(
            "--player-body-gap",
            format!("{:.2}px", (composition.x * 0.052).clamp(36.0 * unit, 70.0 * unit)),
        );
        style.set(
            "--player-panel-maxwidth",
            format!("{:.2}px", (viewport.x - 24.0).max(1.0)),
        );
        style.set(
            "--player-panel-maxheight",
            format!("{:.2}px", (viewport.y - 24.0).max(1.0)),
        );
        (
            style,
            PlayerTextColors {
                accent: accent.to_linear(),
                muted: muted.to_linear(),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_geometry_keeps_viewport_proportions_across_display_scales() {
        // T0: logical geometry ratio only. CSS, real UiScale/DPI and absolute
        // design dimensions are checked independently in the GUI matrix.
        let theme = Theme::for_player(CoverPalette::default(), PlayerLightMode::Auto, None);
        let reference_size = Vec2::new(1920.0, 1080.0);
        let (mut reference, _) = theme.inline(reference_size, 100, None, 1.0, false);
        for size in [Vec2::new(3840.0, 2160.0), Vec2::new(1536.0, 864.0)] {
            let (mut style, _) = theme.inline(size, 100, None, 1.0, false);
            for key in ["--player-cover-size", "--player-title-size", "--player-body-gap"] {
                let length = |value: &str| value.strip_suffix("px").unwrap().parse::<f32>().unwrap();
                let before = length(reference.get(key).unwrap()) / reference_size.y;
                let after = length(style.get(key).unwrap()) / size.y;
                assert!((before - after).abs() < 0.0001, "{key}: {before} vs {after} at {size}");
            }
        }
    }

    #[test]
    fn short_landscape_title_uses_type_floor_and_scales_with_page_zoom() {
        let theme = Theme::for_player(CoverPalette::default(), PlayerLightMode::Auto, None);
        let viewport = Vec2::new(1280.0, 480.0);
        for (zoom, title) in [(50, "24.00px"), (100, "48.00px"), (125, "60.00px")] {
            let (mut style, _) = theme.inline(viewport, zoom, None, 1.0, false);
            assert_eq!(style.get("--player-title-size"), Some(title));
        }
    }
}
