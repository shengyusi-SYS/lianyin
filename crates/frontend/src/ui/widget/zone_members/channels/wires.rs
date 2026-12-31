//! A non-interactive strip between the two columns. Rasterise only when the
//! connections or relative positions change. Scrolling moves the strip intact.
use super::{Editor, draft::Jack, panel::Form};
use bevy::{
    asset::RenderAssetUsages,
    prelude::*,
    render::{
        render_resource::{Extent3d, TextureDimension, TextureFormat},
        renderer::RenderDevice,
    },
    ui::UiGlobalTransform,
};
use bevy_flair::prelude::ClassList;
use bevy_resvg::resvg::tiny_skia::{Paint, PathBuilder, Pixmap, Stroke, Transform};
use std::collections::HashMap;

#[derive(Component)]
pub(super) struct Strip {
    page: Entity,
    last: Option<Geometry>,
}

#[derive(PartialEq)]
struct Geometry {
    size: UVec2,
    scale: f32,
    picking: bool,
    curves: Vec<(f32, f32, bool)>,
}

pub(super) fn mount(world: &mut World, board: Entity, page: Entity) {
    let gap = super::dialog_surface::node(world, board, "channel-gap");
    world.spawn((
        ChildOf(gap),
        Name::new("channel-wires"),
        Strip { page, last: None },
        Node {
            position_type: PositionType::Absolute,
            width: percent(100),
            height: percent(100),
            ..default()
        },
        TextColor::default(),
        ClassList::new("channel-wires"),
        Pickable::IGNORE,
        ImageNode {
            color: Color::NONE,
            ..default()
        },
    ));
}

pub(super) fn draw(
    mut strips: Query<(
        &mut Strip,
        &mut ImageNode,
        Ref<ComputedNode>,
        Ref<UiGlobalTransform>,
        &TextColor,
    )>,
    editors: Query<(Ref<Editor>, &Form)>,
    ports: Query<(Ref<ComputedNode>, Ref<UiGlobalTransform>)>,
    images: Option<ResMut<Assets<Image>>>,
    device: Option<Res<RenderDevice>>,
) {
    let (Some(mut images), Some(device)) = (images, device) else {
        return;
    };
    for (mut strip, mut image, area, transform, tint) in &mut strips {
        if area.is_empty() {
            continue;
        }
        let Ok((editor, form)) = editors.get(strip.page) else {
            continue;
        };
        if strip.last.as_ref().is_some_and(|geometry| !geometry.curves.is_empty()) && image.color != tint.0 {
            image.color = tint.0;
        }
        if !editor.is_changed()
            && !area.is_changed()
            && !transform.is_changed()
            && !form
                .ports
                .iter()
                .any(|p| ports.get(p.button).is_ok_and(|(n, t)| n.is_changed() || t.is_changed()))
        {
            continue;
        }
        let Some(inverse) = transform.try_inverse() else {
            continue;
        };
        let positions: HashMap<_, _> = form
            .ports
            .iter()
            .filter_map(|port| {
                let (node, position) = ports.get(port.button).ok()?;
                if node.is_empty() {
                    return None;
                }
                let point = inverse.transform_point2(position.translation) + area.size() * 0.5;
                Some((port.jack, point.y.round()))
            })
            .collect();
        let mut curves = Vec::new();
        let picked = editor.draft.picked;
        for (row, device) in editor.draft.outputs.iter().enumerate() {
            let Some(map) = &device.map else { continue };
            for (&number, sources) in map {
                let input = Jack::Input(row, number);
                let Some(&end) = positions.get(&input) else { continue };
                for &source in sources {
                    let source = Jack::Source(source);
                    if let Some(&start) = positions.get(&source) {
                        curves.push((start, end, picked == Some(source) || picked == Some(input)));
                    }
                }
            }
        }
        let next = Geometry {
            size: area.size().round().as_uvec2(),
            scale: area.inverse_scale_factor().recip(),
            picking: picked.is_some(),
            curves,
        };
        if strip.last.as_ref() == Some(&next) {
            continue;
        }
        if next.curves.is_empty() {
            image.color = Color::NONE;
            image.image = Handle::default();
        } else {
            let Some(bitmap) = next.raster(device.limits().max_texture_dimension_2d) else {
                continue;
            };
            image.image = images.add(bitmap);
            image.color = tint.0;
        }
        strip.last = Some(next);
    }
}

impl Geometry {
    fn raster(&self, max_side: u32) -> Option<Image> {
        // The strip scrolls with the board. Bound only its mask resolution,
        // never the port coordinates or the scrollable content.
        let size = self.size.min(UVec2::splat(max_side));
        let scale = size.as_vec2() / self.size.as_vec2();
        let transform = Transform::from_scale(scale.x, scale.y);
        let UVec2 { x: width, y: height } = size;
        let mut canvas = Pixmap::new(width, height)?;
        let x = self.size.x as f32;
        for &(start, end, selected) in &self.curves {
            let mut path = PathBuilder::new();
            path.move_to(0., start);
            path.cubic_to(x * 0.5, start, x * 0.5, end, x, end);
            let mut paint = Paint::default();
            let alpha = if selected {
                255
            } else if self.picking {
                38
            } else {
                153
            };
            paint.set_color_rgba8(255, 255, 255, alpha);
            let stroke = Stroke {
                width: self.scale * if selected { 2.5 } else { 1.75 },
                ..default()
            };
            canvas.stroke_path(&path.finish()?, &paint, &stroke, transform, None);
        }
        // tiny-skia stores premultiplied RGBA. Bevy tints a straight white mask.
        let mut data = canvas.take();
        for pixel in data.chunks_exact_mut(4) {
            pixel[..3].fill(255);
        }
        Some(Image::new(
            Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            data,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        ))
    }
}

/// Many outputs at 2× display scale can exceed a mobile adapter's texture
/// height. The logical wire still spans the first and last physical input.
#[test]
fn zone_channels_long_board_reaches_both_ends_within_texture_limit() {
    let strip = Geometry {
        size: UVec2::new(160, 12_288),
        scale: 2.0,
        picking: false,
        curves: vec![(60., 12_228., false)],
    };
    let image = strip.raster(4096).unwrap();
    assert_eq!((image.width(), image.height()), (160, 4096));
    let pixels = image.data.unwrap();
    let depth = 40 * 160 * 4;
    for band in [&pixels[..depth], &pixels[pixels.len() - depth..]] {
        assert!(band.chunks_exact(4).any(|pixel| pixel[3] > 0));
    }
}
