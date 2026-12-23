//! Theme adapter for the library's refresh behavior and default indicator.
use crate::{ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, tokens};
use bevy::prelude::*;
pub use bevy_ui_scroll::pull_to_refresh::{
    PullRefreshConfig, PullRefreshProgress, PullRefreshTarget, PullToRefreshProps, PullToRefreshState, RefreshRequested,
};
use bevy_ui_scroll::pull_to_refresh::{PullToRefresh as DefaultPullToRefresh, PullToRefreshParts};

#[derive(SceneComponent, Default, Clone)]
#[scene(PullToRefreshProps)]
pub struct PullToRefresh;
impl PullToRefresh {
    fn scene(props: PullToRefreshProps) -> impl Scene {
        bsn! { @DefaultPullToRefresh {
            @target: {props.target},
            @pull_label: {props.pull_label},
            @release_label: {props.release_label},
            @refreshing_label: {props.refreshing_label},
            @threshold: {props.threshold},
        } }
    }
}
fn theme_indicators(
    parts: Query<&PullToRefreshParts, (With<PullToRefresh>, Added<PullToRefreshParts>)>,
    mut commands: Commands,
) {
    for parts in &parts {
        commands
            .entity(parts.body)
            .insert((ThemeBackgroundColor(tokens::BG_CARD), ThemeBorderColor(tokens::BORDER)));
        commands
            .entity(parts.caption)
            .insert(ThemeTextColor(tokens::TEXT_SECONDARY));
        commands
            .entity(parts.arrow)
            .insert(ThemeBorderColor(tokens::TEXT_SECONDARY));
        commands
            .entity(parts.spinner)
            .insert(ThemeBorderColor(tokens::SPINNER_COLOR));
    }
}
pub struct PullToRefreshPlugin;
impl Plugin for PullToRefreshPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(bevy_ui_scroll::pull_to_refresh::PullToRefreshPlugin)
            .add_systems(Update, theme_indicators);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn themed_scene_styles_the_library_indicator_without_replacing_its_behavior() {
        let mut app = App::new();
        app.add_plugins((
            bevy::app::TaskPoolPlugin::default(),
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
        ))
        .init_resource::<Time>()
        .add_plugins(PullToRefreshPlugin);
        let viewport = app.world_mut().spawn(Node::default()).id();
        let control = app
            .world_mut()
            .spawn_scene(bsn! { @PullToRefresh { @target: viewport } })
            .unwrap()
            .id();
        app.update();
        let parts = app.world().get::<PullToRefreshParts>(control).unwrap();
        assert!(app.world().get::<DefaultPullToRefresh>(control).is_some());
        assert_eq!(
            app.world().get::<ThemeBackgroundColor>(parts.body).unwrap().0,
            tokens::BG_CARD
        );
        assert_eq!(
            app.world().get::<ThemeBorderColor>(parts.body).unwrap().0,
            tokens::BORDER
        );
        assert_eq!(
            app.world().get::<ThemeTextColor>(parts.caption).unwrap().0,
            tokens::TEXT_SECONDARY
        );
        assert_eq!(
            app.world().get::<ThemeBorderColor>(parts.arrow).unwrap().0,
            tokens::TEXT_SECONDARY
        );
        assert_eq!(
            app.world().get::<ThemeBorderColor>(parts.spinner).unwrap().0,
            tokens::SPINNER_COLOR
        );
        assert_eq!(app.world().get::<PullRefreshTarget>(control).unwrap().0, viewport);
    }
}
