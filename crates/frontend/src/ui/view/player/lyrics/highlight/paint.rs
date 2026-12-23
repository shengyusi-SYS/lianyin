//! Recolor Bevy's retained glyphs after extraction. Parley owns shaping, bidi
//! and wrapping. All coordinates here are in the laid-out text's physical pixels.
use super::{LinePaint, Portion, VisibleWords};
use bevy::{
    prelude::*,
    render::{Extract, ExtractSchedule, RenderApp, sync_world::MainEntity},
    text::{ComputedTextBlock, TextBrush, TextLayoutInfo},
    ui::ComputedStackIndex,
    ui_render::{ExtractedGlyph, ExtractedUiItem, ExtractedUiNodes, RenderUiSystems, stack_z_offsets},
};
use parley::{Affinity, Cluster, Cursor, Layout, Selection};

pub(super) fn install(app: &mut App) {
    if let Some(render) = app.get_sub_app_mut(RenderApp) {
        render.add_systems(
            ExtractSchedule,
            paint
                .after(RenderUiSystems::ExtractText)
                .before(RenderUiSystems::ExtractCursor),
        );
    }
}

struct Band {
    bounds: Rect,
    edge: f32,
    rtl: bool,
}

fn select(layout: &Layout<TextBrush>, start: usize, end: usize, bands: &mut Vec<Band>) {
    if start >= end {
        return;
    }
    let selection = Selection::new(
        Cursor::from_byte_index(layout, start, Affinity::Downstream),
        Cursor::from_byte_index(layout, end, Affinity::Upstream),
    );
    selection.geometry_with(layout, |area, _| {
        let bounds = Rect::new(area.x0 as f32, area.y0 as f32, area.x1 as f32, area.y1 as f32);
        bands.push(Band {
            bounds,
            edge: bounds.max.x,
            rtl: false,
        });
    });
}

fn position_bands(layout: &Layout<TextBrush>, portion: Portion, bands: &mut Vec<Band>) {
    bands.clear();
    select(layout, 0, portion.start, bands);
    let prefix = bands.len();
    select(layout, portion.start, portion.end, bands);
    let active = &mut bands[prefix..];
    if active.is_empty() {
        return;
    }
    let rtl = Cluster::from_byte_index(layout, portion.start).is_some_and(|cluster| cluster.is_rtl());
    // A single syllable may cross a wrap. Spend its duration on the measured advances.
    let mut distance = active.iter().map(|b| b.bounds.width()).sum::<f32>() * portion.progress;
    for band in active {
        let step = distance.min(band.bounds.width());
        band.rtl = rtl;
        band.edge = if rtl {
            band.bounds.max.x - step
        } else {
            band.bounds.min.x + step
        };
        distance -= step;
    }
}

fn tint(glyph: &mut ExtractedGlyph, bands: &[Band], paint: &LinePaint) -> Option<ExtractedGlyph> {
    glyph.color = paint.upcoming;
    let band = bands.iter().find(|b| b.bounds.contains(glyph.translation))?;
    let width = glyph.rect.width();
    let left_width = (band.edge - glyph.translation.x + width * 0.5).round();
    if left_width <= 0.0 || left_width >= width {
        if (left_width >= width) != band.rtl {
            glyph.color = paint.sung;
        }
        return None;
    }
    // Only the glyph crossing the color boundary needs two quads. Keep
    // their total bounds, UVs and baseline identical to the original.
    let cut = glyph.rect.min.x + left_width;
    let mut right = ExtractedGlyph {
        rect: glyph.rect,
        translation: glyph.translation,
        color: if band.rtl { paint.sung } else { paint.upcoming },
    };
    right.rect.min.x = cut;
    right.translation.x += left_width * 0.5;
    glyph.rect.max.x = cut;
    glyph.translation.x -= (width - left_width) * 0.5;
    if !band.rtl {
        glyph.color = paint.sung;
    }
    Some(right)
}

fn paint(
    words: Extract<Res<VisibleWords>>,
    text: Extract<Query<(&ComputedTextBlock, &ComputedStackIndex, &TextLayoutInfo)>>,
    mut nodes: ResMut<ExtractedUiNodes>,
    mut bands: Local<Vec<Band>>,
) {
    for line in &words.0 {
        let key = MainEntity::from(line.entity);
        if !nodes.changed.contains(&key) {
            continue;
        }
        let Ok((block, stack, info)) = text.get(line.entity) else {
            continue;
        };
        let Some((_, items)) = nodes.uinodes.get_mut(&key) else {
            continue;
        };
        position_bands(block.buffer(), line.portion, &mut bands);
        let mut offset = 0;
        for node in items.values_mut() {
            if node.z_order != stack.0 as f32 + stack_z_offsets::TEXT {
                continue;
            }
            let ExtractedUiItem::Glyphs { glyphs, .. } = &mut node.item else {
                continue;
            };
            let count = glyphs.len();
            for index in (0..count).rev() {
                if info
                    .glyphs
                    .get(offset + index)
                    .is_some_and(|g| g.atlas_info.is_alpha_mask)
                    && let Some(right) = tint(&mut glyphs[index], &bands, line)
                {
                    glyphs.insert(index + 1, right);
                }
            }
            offset += count;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lyrics_one_partial_glyph_keeps_the_original_bounds_and_atlas() {
        let band = Band {
            bounds: Rect::new(0., 0., 80., 18.),
            edge: 36.,
            rtl: false,
        };
        let paint = LinePaint {
            entity: Entity::PLACEHOLDER,
            portion: default(),
            sung: LinearRgba::WHITE,
            upcoming: LinearRgba::BLACK,
        };
        let mut left = ExtractedGlyph {
            color: paint.sung,
            translation: Vec2::new(40., 9.),
            rect: Rect::new(101., 211., 115., 227.),
        };
        let right = tint(&mut left, &[band], &paint).unwrap();
        assert_eq!((left.color, right.color), (paint.sung, paint.upcoming));
        assert_eq!((left.rect.max.x, right.rect.min.x), (104., 104.));
        let bounds = |glyph: &ExtractedGlyph| Rect::from_center_size(glyph.translation, glyph.rect.size());
        assert_eq!(bounds(&left).max.x, bounds(&right).min.x);
        assert_eq!(bounds(&left).union(bounds(&right)), Rect::new(33., 1., 47., 17.));
    }
}
