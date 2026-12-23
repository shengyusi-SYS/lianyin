//! Shared bounds and anchor geometry for menus, selects and popovers.
//! Input, modal focus and scrolling remain with each overlay.
use bevy::{
    prelude::*,
    ui::{ComputedUiRenderTargetInfo, UiSystems},
    ui_widgets::{MenuPopup, popover::PopoverAlign},
    window::PrimaryWindow,
};
use bevy_flair::style::StyleSystems;

/// Obscured edges in UI logical pixels. The platform adapter supplies them.
#[derive(Resource, Default, Clone, Copy, PartialEq)]
pub struct OverlayViewportInsets {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl OverlayViewportInsets {
    fn bounds(self, viewport: Vec2, margin: f32) -> Rect {
        let min = Vec2::new(self.left, self.top) + Vec2::splat(margin);
        let max = viewport - Vec2::new(self.right, self.bottom) - Vec2::splat(margin);
        Rect { min, max: max.max(min) }
    }
}

#[derive(Component, Clone, Copy)]
#[require(UiTransform, SizeLimits)]
pub struct AnchoredPlacement {
    pub align: PopoverAlign,
    pub flip_alignment: bool,
    pub prefer_above: bool,
    pub gap: f32,
    pub margin: f32,
}

impl Default for AnchoredPlacement {
    fn default() -> Self {
        Self {
            align: PopoverAlign::Start,
            flip_alignment: false,
            prefer_above: false,
            gap: 4.0,
            margin: 8.0,
        }
    }
}

#[derive(Component, Default)]
struct SizeLimits {
    min_width: SizeLimit,
    max_width: SizeLimit,
    max_height: SizeLimit,
}

// Preserve stylesheet limits when the viewport shrinks, then restore them
// when it grows. A subsequent style update replaces the authored value.
#[derive(Default)]
struct SizeLimit {
    authored: Val,
    applied: Val,
}

impl SizeLimit {
    fn constrain(&mut self, current: Val, cap: f32, resolve: impl FnOnce(Val) -> Option<f32>, cap_auto: bool) -> Val {
        if current != self.applied {
            self.authored = current;
        }
        self.applied = match resolve(self.authored) {
            Some(value) if value > cap => Val::Px(cap),
            None if cap_auto => Val::Px(cap),
            _ => self.authored,
        };
        self.applied
    }
}

pub(super) fn install(app: &mut App) {
    app.init_resource::<OverlayViewportInsets>().add_systems(
        PostUpdate,
        (
            constrain_overlays
                .after(StyleSystems::ApplyComputedProperties)
                .before(UiSystems::Layout),
            position_overlays.after(UiSystems::Layout).before(UiSystems::Clipping),
        ),
    );
}

fn constrain_overlays(
    windows: Query<&Window, With<PrimaryWindow>>,
    scale: Option<Res<UiScale>>,
    insets: Res<OverlayViewportInsets>,
    nodes: Query<&ComputedNode>,
    mut overlays: Query<(
        &AnchoredPlacement,
        &Visibility,
        &ChildOf,
        &ComputedNode,
        &mut SizeLimits,
        &mut Node,
        Has<MenuPopup>,
    )>,
) {
    let Ok(window) = windows.single() else { return };
    let viewport = Vec2::new(window.width(), window.height()) / scale.as_ref().map_or(1.0, |scale| scale.0);
    for (placement, visibility, parent, panel, mut limits, mut node, is_menu) in &mut overlays {
        if *visibility == Visibility::Hidden || node.display == Display::None {
            continue;
        }
        let bounds = insets.bounds(viewport, placement.margin);
        let anchor = nodes
            .get(parent.parent())
            .map_or(viewport, |node| node.size() * node.inverse_scale_factor);
        let width = |val: Val| val.resolve(1.0, anchor.x, viewport, panel.em_size, panel.rem_size).ok();
        let height = |val: Val| val.resolve(1.0, anchor.y, viewport, panel.em_size, panel.rem_size).ok();
        let min_width = limits.min_width.constrain(node.min_width, bounds.width(), width, false);
        let max_width = limits.max_width.constrain(node.max_width, bounds.width(), width, true);
        let max_height = limits
            .max_height
            .constrain(node.max_height, bounds.height(), height, true);
        let overflow = if is_menu {
            Overflow {
                x: OverflowAxis::Clip,
                y: OverflowAxis::Scroll,
            }
        } else {
            node.overflow
        };
        if (node.min_width, node.max_width, node.max_height, node.overflow)
            != (min_width, max_width, max_height, overflow)
        {
            node.min_width = min_width;
            node.max_width = max_width;
            node.max_height = max_height;
            node.overflow = overflow;
        }
    }
}

fn position_overlays(
    insets: Res<OverlayViewportInsets>,
    mut overlays: Query<(
        Entity,
        &AnchoredPlacement,
        &ComputedNode,
        &ComputedUiRenderTargetInfo,
        &ChildOf,
        &Visibility,
        &mut UiTransform,
    )>,
    nodes: Query<&ComputedNode>,
    children: Query<&Children, With<Node>>,
    mut transforms: ParamSet<(Query<&UiGlobalTransform>, Query<&mut UiGlobalTransform>)>,
) {
    for (entity, placement, panel, target, parent, visibility, mut local) in &mut overlays {
        if *visibility == Visibility::Hidden || panel.size() == Vec2::ZERO {
            continue;
        }
        let geometry = transforms.p0();
        let (Ok(anchor), Ok(anchor_transform), Ok(current)) = (
            nodes.get(parent.parent()),
            geometry.get(parent.parent()),
            geometry.get(entity),
        ) else {
            continue;
        };
        let scale = target.scale_factor();
        let matrix = anchor_transform.affine().matrix2;
        if scale <= 0.0 || matrix.determinant() == 0.0 {
            continue;
        }
        let anchor_size = anchor.size() - anchor.border.min_inset - anchor.border.max_inset;
        let anchor_rect = Rect::from_center_size(anchor_transform.translation / scale, anchor_size / scale);
        let bounds = insets.bounds(target.logical_size(), placement.margin);
        let size = panel.size() / scale;
        let center = overlay_origin(anchor_rect, size, bounds, placement) + size * 0.5;
        let delta = center * scale - current.translation;
        if delta.length_squared() < 0.0001 {
            continue;
        }

        // Apply the placement in this layout pass so clipping and picking see
        // the same rectangle. Keep local translation for the next layout pass.
        let resolved = local.translation.resolve(
            scale,
            panel.size(),
            target.physical_size().as_vec2(),
            panel.em_size,
            panel.rem_size,
        );
        let translation = (resolved + matrix.inverse() * delta) / scale;
        local.translation = Val2::px(translation.x, translation.y);
        translate_ui_subtree(entity, delta, &children, &mut transforms.p1());
    }
}

/// Translate a laid-out subtree before clipping and rendering. Callers keep the
/// local transform in sync for the next layout pass.
pub fn translate_ui_subtree(
    entity: Entity,
    delta: Vec2,
    children: &Query<&Children, With<Node>>,
    transforms: &mut Query<&mut UiGlobalTransform>,
) {
    if let Ok(mut transform) = transforms.get_mut(entity) {
        let mut affine = transform.affine();
        affine.translation += delta;
        *transform = affine.into();
    }
    if let Ok(children_of_entity) = children.get(entity) {
        for child in children_of_entity.iter() {
            translate_ui_subtree(child, delta, children, transforms);
        }
    }
}

fn overlay_origin(anchor: Rect, size: Vec2, bounds: Rect, placement: &AnchoredPlacement) -> Vec2 {
    let above = anchor.min.y - placement.gap;
    let below = anchor.max.y + placement.gap;
    let room_above = above - bounds.min.y;
    let room_below = bounds.max.y - below;
    let open_above = if placement.prefer_above {
        room_above >= size.y || room_above >= room_below
    } else {
        room_below < size.y && room_above > room_below
    };
    let y = if open_above { above - size.y } else { below };
    let start = anchor.min.x;
    let end = anchor.max.x - size.x;
    let (primary, alternate) = match placement.align {
        PopoverAlign::Start => (start, end),
        PopoverAlign::End => (end, start),
        PopoverAlign::Center => ((start + end) * 0.5, start),
    };
    let max = (bounds.max - size).max(bounds.min);
    let x = if placement.flip_alignment && (primary < bounds.min.x || primary > max.x) {
        alternate.clamp(bounds.min.x, max.x)
    } else {
        primary.clamp(bounds.min.x, max.x)
    };
    Vec2::new(x, y.clamp(bounds.min.y, max.y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_uses_safe_edges_and_prefers_space_above_the_keyboard() {
        let bounds = OverlayViewportInsets {
            left: 28.0,
            top: 26.0,
            right: 22.0,
            bottom: 220.0,
        }
        .bounds(Vec2::new(320.0, 600.0), 8.0);
        let placement = AnchoredPlacement::default();
        let size = Vec2::new(140.0, 120.0);
        let top_left = Rect::new(12.0, 10.0, 30.0, 25.0);
        assert_eq!(
            overlay_origin(top_left, size, bounds, &placement),
            Vec2::new(36.0, 34.0)
        );
        let bottom_right = Rect::new(292.0, 346.0, 316.0, 372.0);
        assert_eq!(
            overlay_origin(bottom_right, size, bounds, &placement),
            Vec2::new(150.0, 222.0)
        );
    }
}
