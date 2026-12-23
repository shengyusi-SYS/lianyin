//! Cover-derived player colours. Quantization belongs to material-colors;
//! these small mappings retain the player's visual roles rather than a UI skin.
use bevy::color::{Hsla, Srgba};
use bevy::prelude::*;
use material_colors::{
    color::Rgb,
    hct::Hct,
    quantize::{Quantizer, QuantizerCelebi},
    score::Score,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CoverPalette {
    pub available: bool,
    pub hue: f32,
    pub saturation: f32,
    pub lightness: f32,
    pub second_hue: f32,
    pub second_saturation: f32,
    pub second_lightness: f32,
    pub luminance: f32,
    pub chromatic: bool,
}
impl Default for CoverPalette {
    fn default() -> Self {
        Self {
            available: false,
            hue: 0.0,
            saturation: 0.0,
            lightness: 0.5,
            second_hue: 0.0,
            second_saturation: 0.0,
            second_lightness: 0.5,
            luminance: 0.5,
            chromatic: false,
        }
    }
}
impl CoverPalette {
    pub fn extract(image: &image::DynamicImage) -> Self {
        let sample = image
            .resize_exact(64, 64, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let pixels = sample
            .pixels()
            .filter(|p| p[3] >= 128)
            .map(|p| Rgb::new(p[0], p[1], p[2]))
            .collect::<Vec<_>>();
        if pixels.is_empty() {
            return Self::default();
        }
        let luminance = pixels
            .iter()
            .map(|p| (0.2126 * p.red as f32 + 0.7152 * p.green as f32 + 0.0722 * p.blue as f32) / 255.0)
            .sum::<f32>()
            / pixels.len() as f32;
        let colors = QuantizerCelebi::quantize(&pixels, 128);
        let dominant = colors
            .color_to_count
            .iter()
            .max_by_key(|(_, count)| *count)
            .map(|(rgb, _)| *rgb);
        let ranked = Score::score(&colors.color_to_count, Some(4), dominant, None);
        let Some(primary) = ranked.first().copied().or(dominant) else {
            return Self::default();
        };
        let secondary = ranked.get(1).copied().unwrap_or(primary);
        let hsl = |p: Rgb| Hsla::from(Srgba::rgb_u8(p.red, p.green, p.blue));
        let main = hsl(primary);
        let second = hsl(secondary);
        let hct: Hct = primary.into();
        let chromatic = hct.get_chroma() >= 5.0;
        Self {
            available: true,
            hue: main.hue,
            saturation: if chromatic {
                main.saturation.clamp(0.32, 0.74)
            } else {
                main.saturation.min(0.22)
            },
            lightness: main.lightness.clamp(0.17, 0.78),
            second_hue: second.hue,
            second_saturation: second.saturation,
            second_lightness: second.lightness,
            luminance,
            chromatic,
        }
    }
    pub fn scene(self, dark: bool) -> lianyin_player_scene::Palette {
        let rgb = |h, s, l| Color::from(Hsla::new(h, s, l, 1.0)).to_linear();
        if !self.available {
            let base = rgb(0.0, 0.0, if dark { 0.11 } else { 0.925 });
            return lianyin_player_scene::Palette {
                base,
                accent: base,
                second: base,
                shadow: base,
                dark: if dark { 1.0 } else { 0.0 },
            };
        }
        let accent_s = if self.chromatic {
            (self.saturation * 0.92 + 0.06).clamp(0.34, 0.66)
        } else {
            0.08
        };
        let accent_l = if dark {
            (self.lightness * 0.56 + 0.33).clamp(0.6, 0.74)
        } else {
            (self.lightness * 0.58 + 0.12).clamp(0.29, 0.43)
        };
        let base = rgb(self.hue, 0.135, if dark { 0.072 } else { 0.925 });
        lianyin_player_scene::Palette {
            base,
            accent: rgb(self.hue, accent_s, accent_l),
            second: rgb(self.second_hue, self.second_saturation, self.second_lightness),
            shadow: if dark {
                LinearRgba::new(base.red * 0.42, base.green * 0.42, base.blue * 0.42, 1.0)
            } else {
                rgb(self.hue, 0.16, 0.105)
            },
            dark: if dark { 1.0 } else { 0.0 },
        }
    }
}
