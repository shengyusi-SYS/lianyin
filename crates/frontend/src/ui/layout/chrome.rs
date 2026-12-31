//! All ordinary chrome uses logical UI pixels. The content frame has already
//! taken the platform side insets out of the available width.
use super::*;
use crate::ui::{
    view::player::OrdinaryZoneAnchor,
    widget::control_bar::{UiControlBar, UiControlBarProgressRow},
};

#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub(crate) struct ShellToolbarMetrics {
    pub height: f32,
    pub offset: f32,
    pub gap: f32,
    pub width: f32,
    pub viewport_height: f32,
    pub inline: bool,
}

impl Default for ShellToolbarMetrics {
    fn default() -> Self {
        Self::for_view(390., 844.)
    }
}

impl ShellToolbarMetrics {
    fn for_view(width: f32, height: f32) -> Self {
        let short = height < 600.;
        Self {
            width,
            viewport_height: height,
            inline: width >= 520. && width > height,
            height: if short || width < 768. { 44. } else { 48. },
            offset: if short { 8. } else { (0.02 * height).clamp(12., 20.) },
            gap: if short {
                8.
            } else if width < 768. {
                12.
            } else {
                16.
            },
        }
    }

    pub fn reserve(&self) -> f32 {
        self.offset + self.height + self.gap
    }

    pub(super) fn controls_height(&self) -> f32 {
        if !self.inline {
            MOBILE_PLAYER_HEIGHT + CHROME_GAP + NAVIGATION_HEIGHT
        } else if self.width < 900. {
            56.
        } else {
            60.
        }
    }
}

pub(super) fn measure(
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    scale: Option<Res<UiScale>>,
    mut metrics: ResMut<ShellToolbarMetrics>,
) {
    let Ok(window) = windows.single() else { return };
    let scale = scale.as_deref().map_or(1., |scale| scale.0);
    metrics.set_if_neq(ShellToolbarMetrics::for_view(
        window.width() / scale,
        window.height() / scale,
    ));
}

#[derive(Component, Default, Clone)]
pub(crate) struct ShellControls;

/// The playback bar and navigation stay mounted across rotations. Move only
/// their surface decoration between the shared and separate containers.
pub(crate) fn update_bottom_bar_visibility(
    mut commands: Commands,
    metrics: Res<ShellToolbarMetrics>,
    controls: Query<Entity, With<ShellControls>>,
    playback: Query<Entity, With<UiControlBar>>,
    nav: Query<Entity, With<ShellNavigationBar>>,
    timeline: Query<(Entity, Ref<Visibility>), With<UiControlBarProgressRow>>,
    mut anchor: Query<&mut OrdinaryZoneAnchor>,
    mut nodes: Query<&mut Node>,
    mut classes: Query<&mut ClassList>,
    panes: Query<&ShellGlassPane>,
    added: Query<(), Added<UiControlBar>>,
) {
    let inline = metrics.inline;
    let small = metrics.width < 900.;
    let changed = metrics.is_changed() || !added.is_empty();
    let bar_classes = playback.single().ok().and_then(|bar| classes.get_mut(bar).ok());
    let solo = bar_classes.as_ref().is_some_and(|c| c.contains("overlay-only"));
    let status_changed = bar_classes.as_ref().is_some_and(|c| c.is_changed());
    for (row, visibility) in &timeline {
        if (changed || status_changed || visibility.is_changed())
            && let Ok(mut node) = nodes.get_mut(row)
        {
            let display = if inline && !solo && *visibility != Visibility::Hidden {
                Display::Flex
            } else {
                Display::None
            };
            let margin = if small {
                UiRect::horizontal(px(2))
            } else {
                UiRect::new(px(4), px(8), px(0), px(0))
            };
            if node.display != display || node.margin != margin {
                node.display = display;
                node.margin = margin;
            }
        }
    }
    if !changed {
        return;
    }
    let (Ok(root), Ok(bar), Ok(nav)) = (controls.single(), playback.single(), nav.single()) else {
        return;
    };
    let mut decorate = |entity, pane: Option<ShellGlassPane>| {
        if panes.get(entity).ok().copied() == pane {
            return;
        }
        if let Some(pane) = pane {
            commands.entity(entity).insert(pane);
        } else {
            commands
                .entity(entity)
                .remove::<(ShellGlassPane, bevy_liquid_glass::GlassNode)>();
        }
    };
    decorate(root, inline.then_some(ShellGlassPane::Playback));
    decorate(bar, (!inline).then_some(ShellGlassPane::Playback));
    decorate(nav, (!inline).then_some(ShellGlassPane::Navigation));
    if let Ok(mut node) = nodes.get_mut(root) {
        let inset = (metrics.width * 0.028).min(if metrics.width < 768. { 16. } else { 24. });
        node.width = percent(100.0 - 200.0 * inset / metrics.width.max(1.0));
        node.height = px(metrics.controls_height());
        node.flex_direction = if inline {
            FlexDirection::Row
        } else {
            FlexDirection::Column
        };
        node.column_gap = px(if small { 8. } else { 16. });
    }
    if let Ok(mut node) = nodes.get_mut(bar) {
        node.width = if inline { Val::ZERO } else { percent(100) };
        node.height = px(if inline {
            metrics.controls_height()
        } else {
            MOBILE_PLAYER_HEIGHT
        });
        node.flex_grow = if inline { 1. } else { 0. };
        node.column_gap = px(if inline && small { 4. } else { 8. });
        node.padding = if inline {
            UiRect::left(px(10))
        } else {
            UiRect::new(px(12), px(10), px(0), px(0))
        };
    }
    if let Ok(mut node) = nodes.get_mut(nav) {
        node.width = if !inline {
            percent(100)
        } else if small {
            px((0.33 * metrics.width).clamp(188., 268.))
        } else {
            px((0.34 * metrics.width).clamp(308., 368.))
        };
        node.height = px(if inline {
            metrics.controls_height()
        } else {
            NAVIGATION_HEIGHT
        });
        node.padding = if !inline {
            UiRect::axes(px(8), px(4))
        } else if small {
            UiRect::horizontal(px(6))
        } else {
            UiRect::new(px(12), px(8), px(0), px(0))
        };
    }
    if let Ok(mut classes) = classes.get_mut(nav) {
        ui_widget::design_system::set_class(&mut classes, "inline", inline);
    }
    if let Ok(mut value) = anchor.single_mut() {
        *value = if metrics.width < 768. {
            OrdinaryZoneAnchor::Compact
        } else {
            OrdinaryZoneAnchor::Desktop
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controls_follow_orientation_and_available_height() {
        let stacked = ShellToolbarMetrics::for_view(820., 1180.);
        assert_eq!(stacked.controls_height(), 124.);
        let inline = ShellToolbarMetrics::for_view(1180., 820.);
        assert_eq!(inline.controls_height(), 60.);
        let short = ShellToolbarMetrics::for_view(640., 360.);
        assert_eq!((short.controls_height(), short.reserve()), (56., 60.));
    }
}
