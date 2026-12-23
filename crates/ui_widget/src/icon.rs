//! Monochrome SVG loading and the shared theme/CSS color bridge.
use bevy::{
    asset::{AssetPath, LoadBuilder},
    prelude::*,
};
use bevy_resvg::prelude::*;

/// Load a currentColor icon as a white mask. Runtime color stays on ImageNode;
/// the SVG is parsed/rasterized independently of theme and hover changes.
pub fn load<'a>(builder: LoadBuilder<'_>, path: impl Into<AssetPath<'a>>) -> Handle<SvgAsset> {
    builder
        .with_settings::<SvgAssetLoaderSettings>(|settings| {
            settings.options.style_sheet = Some("svg { color: white; }".into());
        })
        .load(path)
}

/// Keep a multicolor asset independent of inherited text/hover color.
#[derive(Component, Default, Clone)]
pub struct PreserveIconColors;

/// Hosts install this alongside SvgPlugin. It needs no renderer or assets itself.
pub struct IconColorPlugin;
impl Plugin for IconColorPlugin {
    fn build(&self, app: &mut App) {
        // CSS, theme propagation and asynchronous raster installation finish
        // before extraction. Commit the final tint without waiting another frame.
        app.add_systems(Last, sync_color);
    }
}

fn sync_color(
    mut icons: Query<
        (&TextColor, &mut SvgColor, Option<&mut ImageNode>),
        (
            With<UiSvg>,
            Without<PreserveIconColors>,
            Or<(Changed<TextColor>, Added<UiSvg>, Added<ImageNode>)>,
        ),
    >,
) {
    for (text, mut color, image) in &mut icons {
        if color.0 != text.0 {
            color.0 = text.0;
        }
        if let Some(mut image) = image
            && image.color != text.0
        {
            image.color = text.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_icon_color_updates_existing_image_and_preserves_multicolor_assets() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, IconColorPlugin));
        let red = Color::srgb(1., 0.1, 0.2);
        let icon = app
            .world_mut()
            .spawn((UiSvg::default(), TextColor(red), ImageNode::default()))
            .id();
        let original = app
            .world_mut()
            .spawn((
                UiSvg::default(),
                PreserveIconColors,
                TextColor(red),
                ImageNode::default(),
            ))
            .id();
        app.update();
        assert_eq!(app.world().get::<ImageNode>(icon).unwrap().color, red);
        assert_eq!(app.world().get::<SvgColor>(icon).unwrap().0, red);
        assert_eq!(app.world().get::<ImageNode>(original).unwrap().color, Color::WHITE);
        let handle = app.world().get::<ImageNode>(icon).unwrap().image.clone();
        app.world_mut().get_mut::<TextColor>(icon).unwrap().0 = Color::srgb(0.2, 0.8, 1.);
        app.update();
        assert_eq!(
            app.world().get::<ImageNode>(icon).unwrap().color,
            Color::srgb(0.2, 0.8, 1.)
        );
        assert_eq!(app.world().get::<ImageNode>(icon).unwrap().image, handle);
    }
}
