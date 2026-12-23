//! LianYin theme builders and thin composition of the independent scroll/list crates.
mod widget;
use bevy::{
    input_focus::{FocusCause, FocusGained, InputFocus},
    prelude::*,
};
pub use bevy_ui_scroll::{
    EnhancedScroll, OverscrollBehavior, Scroll, ScrollBehavior, ScrollGestureCapture, ScrollInput, ScrollInputKind,
    ScrollSnap, ScrollSnapAxis, ScrollSnapPoint, ScrollSnapStatus, ScrollSource, ScrollToOffset, ScrollToSnap,
    SmoothScroll, SnapTarget, StopScroll,
};
use bevy_ui_virtual_list::{PooledListScrollInput, PooledListScrollTarget};
pub use widget::*;

pub struct ScrollPlugin;
impl Plugin for ScrollPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(bevy_ui_scroll::ScrollPlugin)
            .add_systems(
                PostUpdate,
                show_overflow_scrollbars
                    .after(bevy::ui::UiSystems::Layout)
                    .before(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate),
            )
            .add_observer(reveal_focused_child)
            .add_observer(position_virtual_list)
            .add_observer(cancel_virtual_navigation);
    }
}

/// Scroll a horizontal row only as far as needed to reveal its direct
/// keyboard target. Pointer and restored focus leave the offset alone.
#[derive(Component)]
pub struct RevealFocusedChild;

fn reveal_focused_child(
    event: On<FocusGained>,
    focus: Res<InputFocus>,
    items: Query<(&ChildOf, &ComputedNode, &UiGlobalTransform)>,
    rails: Query<(&ComputedNode, &UiGlobalTransform, &ScrollPosition), With<RevealFocusedChild>>,
    mut commands: Commands,
) {
    if event.cause != FocusCause::Navigated || focus.get() != Some(event.entity) {
        return;
    }
    let Ok((parent, button, position)) = items.get(event.entity) else {
        return;
    };
    let entity = parent.parent();
    let Ok((viewport, origin, scroll)) = rails.get(entity) else {
        return;
    };
    let center = position.translation.x - origin.translation.x;
    let half_viewport = viewport.size().x / 2.0;
    let half_button = button.size().x / 2.0;
    let left = center - half_button + half_viewport;
    let right = center + half_button - half_viewport;
    let delta = if left < 0.0 { left } else { right.max(0.0) };
    if delta.abs() >= 1.0 {
        let mut offset = scroll.0;
        offset.x += delta * viewport.inverse_scale_factor();
        commands.trigger(ScrollToOffset {
            entity,
            offset,
            behavior: ScrollBehavior::Instant,
        });
    }
}

fn show_overflow_scrollbars(
    targets: Query<Ref<ComputedNode>>,
    mut bars: Query<(&bevy::ui_widgets::Scrollbar, &mut Visibility), With<OverflowScrollbar>>,
) {
    for (bar, mut visibility) in &mut bars {
        let Ok(target) = targets.get(bar.target) else {
            visibility.set_if_neq(Visibility::Hidden);
            continue;
        };
        if target.is_changed() || visibility.is_added() {
            let available = target.size().y - target.scrollbar_size.y;
            let visible = available > 0.0 && target.content_size().y > available;
            visibility.set_if_neq(if visible {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }
    }
}
fn position_virtual_list(
    mut event: On<PooledListScrollTarget>,
    positions: Query<&ScrollPosition, With<EnhancedScroll>>,
    mut commands: Commands,
) {
    if let Ok(position) = positions.get(event.entity) {
        let offset = Vec2::new(position.x, event.offset);
        event.take_over();
        commands.trigger(ScrollToOffset {
            entity: event.entity,
            offset,
            behavior: ScrollBehavior::Instant,
        });
    }
}
fn cancel_virtual_navigation(event: On<ScrollInput>, mut commands: Commands) {
    commands.trigger(PooledListScrollInput {
        scroll_owner: event.entity,
    });
}

#[cfg(test)]
mod tests;
