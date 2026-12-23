//! Opt-in experiment using only the prototype's 18 bundled cover samples.
//! Emits actual material-colors output; does not start the application or read its data.
use anyhow::{Context, Result};
use bevy::color::{Hsla, Srgba};
use material_colors::{
    color::Rgb,
    dynamic_color::Variant,
    hct::Hct,
    quantize::{Quantizer, QuantizerCelebi},
    scheme::Scheme,
    score::Score,
    theme::ThemeBuilder,
};
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf, time::Instant};

fn hex(rgb: Rgb) -> String {
    format!("#{}", rgb.as_hex())
}

fn scheme(value: Scheme) -> Value {
    json!({
        "paper": hex(value.surface), "raised": hex(value.surface_container_low),
        "ink": hex(value.on_surface), "muted": hex(value.on_surface_variant),
        "accent": hex(value.primary), "onAccent": hex(value.on_primary),
        "accentSoft": hex(value.primary_container), "line": hex(value.outline_variant),
        "secondary": hex(value.secondary), "tertiary": hex(value.tertiary)
    })
}

fn cover_palette(primary: Rgb, secondary: Rgb, luminance: f64) -> Value {
    let hsl = |rgb: Rgb| Hsla::from(Srgba::rgb_u8(rgb.red, rgb.green, rgb.blue));
    let main = hsl(primary);
    let second = hsl(secondary);
    // Match the prototype's output range, while keeping selection in the library.
    let hct: Hct = primary.into();
    let chromatic = hct.get_chroma() >= 5.0;
    let saturation = if chromatic {
        main.saturation.clamp(0.32, 0.74)
    } else {
        main.saturation.min(0.22)
    };
    json!({
        "hue": main.hue, "saturation": saturation,
        "lightness": main.lightness.clamp(0.17, 0.78),
        "secondHue": second.hue, "secondSaturation": second.saturation,
        "secondLightness": second.lightness, "luminance": luminance,
        "chromatic": chromatic
    })
}

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let source = PathBuf::from(args.next().context("expected prototype public/covers directory")?);
    let output = PathBuf::from(args.next().context("expected output directory")?);
    anyhow::ensure!(args.next().is_none(), "expected exactly two directory arguments");
    fs::create_dir_all(&output)?;
    let mut rows = Vec::new();
    for index in 1..=18 {
        let name = format!("cover-{index:02}.webp");
        let image = image::open(source.join(&name)).with_context(|| format!("decode {name}"))?;
        // Both algorithms receive these same 4096 pixels; browser resampling is excluded.
        let sample = image
            .resize_exact(64, 64, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let sample_name = format!("sample-{index:02}.png");
        sample.save(output.join(&sample_name))?;
        let pixels: Vec<_> = sample
            .pixels()
            .filter(|p| p[3] >= 128)
            .map(|p| Rgb::new(p[0], p[1], p[2]))
            .collect();
        anyhow::ensure!(!pixels.is_empty(), "{name} has no opaque samples");
        let luminance = pixels
            .iter()
            .map(|p| (0.2126 * f64::from(p.red) + 0.7152 * f64::from(p.green) + 0.0722 * f64::from(p.blue)) / 255.0)
            .sum::<f64>()
            / pixels.len() as f64;
        let started = Instant::now();
        let quantized = QuantizerCelebi::quantize(&pixels, 128);
        let dominant = quantized
            .color_to_count
            .iter()
            .max_by_key(|(_, count)| *count)
            .map(|(rgb, _)| *rgb)
            .context("quantizer returned no colors")?;
        let defaults = Score::score(&quantized.color_to_count, Some(4), None, None);
        // A grayscale cover should not acquire Google's default blue fallback.
        let ranked = Score::score(&quantized.color_to_count, Some(4), Some(dominant), None);
        let primary = *ranked.first().context("scorer returned no colors")?;
        let secondary = ranked.get(1).copied();
        let hct: Hct = primary.into();
        let chroma = hct.get_chroma();
        let default_theme = ThemeBuilder::with_source(defaults[0]).build();
        let variant = if chroma < 5.0 {
            Variant::Monochrome
        } else {
            Variant::TonalSpot
        };
        let adapted = ThemeBuilder::with_source(primary).variant(variant).build();
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        let mut clusters: Vec<_> = quantized.color_to_count.iter().collect();
        clusters.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
        rows.push(json!({
            "file": name, "sample": sample_name, "pixelCount": pixels.len(),
            "source": hex(primary), "sourceChroma": chroma,
            "secondary": secondary.map(hex), "defaultSource": hex(defaults[0]),
            "ranked": ranked.iter().copied().map(hex).collect::<Vec<_>>(),
            "palette": cover_palette(primary, secondary.unwrap_or(primary), luminance),
            "defaultSchemes": {"light": scheme(default_theme.schemes.light), "dark": scheme(default_theme.schemes.dark)},
            "adaptedSchemes": {"light": scheme(adapted.schemes.light), "dark": scheme(adapted.schemes.dark)},
            "clusters": clusters.iter().take(8).map(|(rgb,count)| json!({"color": hex(**rgb), "count": **count})).collect::<Vec<_>>(),
            "extractionAndSchemesMs": elapsed
        }));
    }
    fs::write(
        output.join("material.json"),
        serde_json::to_vec_pretty(&json!({
            "library": "material-colors 0.5.0", "sampleSize": [64,64], "rows": rows
        }))?,
    )?;
    eprintln!("extracted 18 bundled samples into {}", output.display());
    Ok(())
}
