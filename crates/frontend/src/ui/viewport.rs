//! Available UI width after applying the user's UI scale.

use bevy::{prelude::*, ui::UiSystems, window::PrimaryWindow};

#[derive(Resource, Default, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ViewportSize {
    #[default]
    Compact,
    Small,
    Medium,
    Wide,
    Large,
    ExtraLarge,
    UltraWide,
}

impl ViewportSize {
    fn from_width(width: f32) -> Self {
        match width {
            width if width >= 1440.0 => Self::UltraWide,
            width if width >= 1280.0 => Self::ExtraLarge,
            width if width >= 1024.0 => Self::Large,
            width if width >= 900.0 => Self::Wide,
            width if width >= 768.0 => Self::Medium,
            width if width >= 640.0 => Self::Small,
            _ => Self::Compact,
        }
    }
}

/// Applies the viewport-dependent fields of an otherwise native node.
#[derive(Component, Clone, Copy)]
#[require(Node)]
pub(crate) struct WidthLayout(pub fn(&mut Node, ViewportSize));

/// Use the exact logical width when a full-width viewport needs pixel insets.
#[derive(Component, Clone, Copy)]
#[require(Node)]
pub(crate) struct ViewportWidthLayout(pub fn(&mut Node, f32, ViewportSize));

#[derive(Component, Clone, Copy)]
#[require(TextFont)]
pub(crate) struct WidthFont(pub fn(&mut TextFont, ViewportSize));

/// Primary pointer geometry is independent of the available window width.
#[derive(Resource, Default)]
pub(crate) struct TouchControls;

pub(crate) struct ViewportPlugin;

impl Plugin for ViewportPlugin {
    fn build(&self, app: &mut App) {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        app.init_resource::<TouchControls>();
        app.init_resource::<UiScale>()
            .init_resource::<ViewportSize>()
            .add_systems(PreStartup, update_viewport_size)
            .add_systems(
                PostUpdate,
                (
                    update_viewport_size,
                    apply_width_styles.run_if(resource_changed::<ViewportSize>),
                    apply_exact_width_layouts,
                )
                    .chain()
                    .before(UiSystems::Prepare),
            )
            .add_observer(on_layout_insert)
            .add_observer(on_font_insert);
    }
}

fn apply_exact_width_layouts(
    windows: Query<Ref<Window>, With<PrimaryWindow>>,
    scale: Res<UiScale>,
    viewport: Res<ViewportSize>,
    mut layouts: Query<(Ref<ViewportWidthLayout>, &mut Node)>,
) {
    let Ok(window) = windows.single() else { return };
    let width = window.width() / scale.0;
    let resized = window.is_changed() || scale.is_changed();
    for (layout, mut node) in &mut layouts {
        if resized || layout.is_changed() || node.is_changed() {
            let mut desired = node.clone();
            (layout.0)(&mut desired, width, *viewport);
            node.set_if_neq(desired);
        }
    }
}

pub(super) fn update_viewport_size(
    windows: Query<Ref<Window>, With<PrimaryWindow>>,
    scale: Res<UiScale>,
    mut viewport: ResMut<ViewportSize>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    if window.is_changed() || scale.is_changed() {
        viewport.set_if_neq(ViewportSize::from_width(window.width() / scale.0));
    }
}

fn apply_width_styles(
    viewport: Res<ViewportSize>,
    mut layouts: Query<(&WidthLayout, &mut Node)>,
    mut fonts: Query<(&WidthFont, &mut TextFont)>,
) {
    for (style, node) in &mut layouts {
        apply(node, style.0, *viewport);
    }
    for (style, font) in &mut fonts {
        apply(font, style.0, *viewport);
    }
}

fn apply<C: Clone + PartialEq>(mut component: Mut<C>, style: fn(&mut C, ViewportSize), viewport: ViewportSize) {
    let mut value = component.clone();
    style(&mut value, viewport);
    component.set_if_neq(value);
}

fn on_layout_insert(
    event: On<Insert<WidthLayout>>,
    viewport: Res<ViewportSize>,
    mut layouts: Query<(&WidthLayout, &mut Node)>,
) {
    if let Ok((style, node)) = layouts.get_mut(event.entity) {
        apply(node, style.0, *viewport);
    }
}

fn on_font_insert(
    event: On<Insert<WidthFont>>,
    viewport: Res<ViewportSize>,
    mut fonts: Query<(&WidthFont, &mut TextFont)>,
) {
    if let Ok((style, font)) = fonts.get_mut(event.entity) {
        apply(font, style.0, *viewport);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_styles_use_scaled_window_width_and_initialize_new_entities() {
        let mut app = App::new();
        app.add_plugins(ViewportPlugin);
        let window = app
            .world_mut()
            .spawn((
                PrimaryWindow,
                Window {
                    resolution: bevy::window::WindowResolution::new(800, 600),
                    ..default()
                },
            ))
            .id();
        let width = WidthLayout(|node, size| {
            node.padding.left = Val::Px(if size >= ViewportSize::Medium { 24.0 } else { 12.0 });
        });
        let first = app.world_mut().spawn(width).id();
        app.update();
        assert_eq!(app.world().get::<Node>(first).unwrap().padding.left, Val::Px(24.0));

        app.world_mut().resource_mut::<UiScale>().0 = 1.25;
        app.update();
        assert_eq!(*app.world().resource::<ViewportSize>(), ViewportSize::Small);
        assert_eq!(app.world().get::<Node>(first).unwrap().padding.left, Val::Px(12.0));
        let second = app.world_mut().spawn(width).id();
        assert_eq!(app.world().get::<Node>(second).unwrap().padding.left, Val::Px(12.0));

        app.world_mut().clear_trackers();
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .resolution
            .set(810.0, 600.0);
        app.update();
        assert_eq!(app.world().get::<Node>(second).unwrap().padding.left, Val::Px(12.0));
        assert!(!app.world().entity(second).get_ref::<Node>().unwrap().is_changed());
    }
}
