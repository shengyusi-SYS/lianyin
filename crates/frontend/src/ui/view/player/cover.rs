//! One decoded cover and its palette, shared by foreground UI and scene input.
use super::palette::CoverPalette;
use bevy::{asset::RenderAssetUsages, prelude::*};

// Only active playback consumers populate this bounded index. Generic library
// and queue thumbnails retain their existing disk/decode path without scoring.
fn palettes() -> &'static moka::sync::Cache<String, CoverPalette> {
    static PALETTES: std::sync::OnceLock<moka::sync::Cache<String, CoverPalette>> = std::sync::OnceLock::new();
    PALETTES.get_or_init(|| moka::sync::Cache::new(32))
}

pub(super) struct DecodedCover {
    pub cover: Image,
    pub palette: super::palette::CoverPalette,
}

pub(crate) fn cached_cover_palette(hash: &str) -> Option<CoverPalette> {
    palettes().get(hash)
}

pub(crate) fn cover_palette(hash: &str, cover: &image::DynamicImage) -> CoverPalette {
    palettes().get_with_by_ref(hash, || CoverPalette::extract(cover))
}

pub(crate) fn load_cover_palette(hash: &str) -> Option<CoverPalette> {
    palettes().optionally_get_with_by_ref(hash, || {
        lianyin_share::load_decoded_cover_from_disk(hash).map(|cover| CoverPalette::extract(&cover))
    })
}

pub(super) fn prepare_decoded_cover(hash: &str, cover: image::DynamicImage) -> DecodedCover {
    let palette = cover_palette(hash, &cover);
    let (width, height) = (cover.width(), cover.height());
    let side = width.min(height);
    // The sleeve, reflection and lyrics thumbnail share this square texture.
    let cover = if width == height {
        cover
    } else {
        cover.crop_imm((width - side) / 2, (height - side) / 2, side, side)
    };
    DecodedCover {
        cover: Image::from_dynamic(cover, true, RenderAssetUsages::RENDER_WORLD),
        palette,
    }
}

#[cfg(test)]
pub(super) fn decode_cover_images(bytes: &[u8]) -> Option<DecodedCover> {
    let cover = image::load_from_memory(bytes).ok()?;
    Some(DecodedCover {
        palette: CoverPalette::extract(&cover),
        cover: Image::from_dynamic(cover, true, RenderAssetUsages::RENDER_WORLD),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn encoded_color(color: [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(8, 8, image::Rgba(color));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    // T1: decode output and the real cover -> scene asset boundary. No renderer or IO.
    #[test]
    fn decoding_preserves_cover_pixels_and_extracts_palette() {
        let decoded = decode_cover_images(&encoded_color([255, 30, 0, 255])).unwrap();
        assert_eq!(decoded.cover.texture_descriptor.size.width, 8);
        assert_eq!(decoded.cover.texture_descriptor.size.height, 8);
        assert_eq!(&decoded.cover.data.as_ref().unwrap()[..4], &[255, 30, 0, 255]);
        assert!(decoded.palette.chromatic);
        assert!(decode_cover_images(b"invalid cover").is_none());
    }

    #[test]
    fn fullscreen_cover_keeps_center_pixels_without_resampling() {
        for (width, height, expected) in [(4, 2, [1, 2, 5, 6]), (2, 4, [2, 3, 4, 5]), (2, 2, [0, 1, 2, 3])] {
            let source =
                image::RgbaImage::from_fn(width, height, |x, y| image::Rgba([(y * width + x) as u8, 0, 0, 255]));
            let decoded = prepare_decoded_cover("test-fullscreen-crop", source.into());
            assert_eq!(decoded.cover.size(), UVec2::splat(2), "{width}x{height}");
            let pixels: Vec<_> = decoded.cover.data.unwrap().chunks_exact(4).map(|p| p[0]).collect();
            assert_eq!(pixels, expected, "{width}x{height}");
        }
    }

    #[test]
    fn current_cover_and_scene_share_one_texture_across_replacement_and_clear() {
        let mut world = World::new();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<super::super::scene::LiveCover>();
        world.insert_resource(super::super::PlayerPageCoverState {
            cover_hash: "current".into(),
            ..default()
        });
        let cover = world.spawn(super::super::PlayerPageCover).id();
        assert!(super::super::update_player_page_cover_if_current(
            &mut world,
            "current",
            decode_cover_images(&encoded_color([230, 40, 0, 255]))
        ));
        world.flush();
        let first = world.get::<ImageNode>(cover).unwrap().image.clone();
        let first_palette = world.resource::<super::super::scene::LiveCover>().palette;
        assert_eq!(
            world.resource::<Assets<Image>>().len(),
            1,
            "a decoded cover must not allocate an unused background texture"
        );
        assert_eq!(
            world.resource::<super::super::scene::LiveCover>().image.as_ref(),
            Some(&first)
        );
        assert!(!super::super::update_player_page_cover_if_current(
            &mut world,
            "old",
            decode_cover_images(&encoded_color([0, 40, 230, 255]))
        ));
        world.flush();
        assert_eq!(world.get::<ImageNode>(cover).unwrap().image, first);
        assert_eq!(
            world.resource::<super::super::scene::LiveCover>().palette,
            first_palette
        );
        assert_eq!(world.resource::<Assets<Image>>().len(), 1);
        assert!(super::super::update_player_page_cover_if_current(
            &mut world,
            "current",
            decode_cover_images(&encoded_color([0, 40, 230, 255]))
        ));
        world.flush();
        let current = &world.get::<ImageNode>(cover).unwrap().image;
        assert_ne!(current, &first);
        assert_eq!(
            world.resource::<super::super::scene::LiveCover>().image.as_ref(),
            Some(current)
        );
        assert_ne!(
            world.resource::<super::super::scene::LiveCover>().palette,
            first_palette
        );
        super::super::update_player_page_cover(&mut world, None);
        world.flush();
        assert!(world.get::<ImageNode>(cover).is_none());
        assert!(world.resource::<super::super::scene::LiveCover>().image.is_none());
    }
}
