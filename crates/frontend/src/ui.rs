use bevy::{input_focus::tab_navigation::TabNavigationPlugin, prelude::*};

use crate::{
    plugin::svg_icon::SvgIconPlugin,
    router_setup::FrontendRouterPlugin,
    runtime_assets::FatalAssetShortCircuit,
    ui::{
        layout::UiLayoutPlugin, observer::ObserverPlugin, playback_display_clock::PlaybackDisplayClockPlugin,
        playback_projection::PlaybackProjectionPlugin, player_state_cache::PlayerStateCachePlugin, popup::PopupPlugin,
        uses::UiUsesPlugin, widget::WidgetPlugin,
    },
};

pub(crate) mod assisted_activation;
pub(crate) mod catalog_refresh;
pub(crate) mod catalog_source;
pub(crate) mod display_name;
pub(crate) mod foreground_activation;
pub(crate) mod layout;
mod observer;
pub mod playback_display_clock;
pub mod playback_projection;
pub(crate) mod player_state_cache;
pub mod popup;
pub(crate) mod source_label;
pub mod ui_component;
pub mod ui_event;
mod uses;
pub mod view;
pub(crate) mod viewport;
pub(crate) use lianyin_share::volume;
pub mod widget;
pub(crate) mod zone_view_interests;

pub struct UiPlugin;
impl Plugin for UiPlugin {
    fn build(&self, app: &mut App) {
        // On-screen Back actions need the same policy on every platform,
        // including iOS, which has no platform Back input adapter.
        app.add_plugins(crate::plugin::back_navigation::BackNavigationPlugin);
        #[cfg(any(
            target_os = "android",
            target_os = "linux",
            target_os = "windows",
            target_os = "macos"
        ))]
        app.add_plugins(crate::plugin::platform_back::PlatformBackPlugin);
        // 启动期资源缺失：仅安装最小错误态视图，跳过主 UI 栈。
        if app.world().contains_resource::<FatalAssetShortCircuit>() {
            view::fatal_error::install(app);
            info!("UIPlugin entered fatal-assets short-circuit mode");
            return;
        }

        // UiTheme 由 UiWidgetPlugin 初始化
        app.add_plugins(TabNavigationPlugin)
            .add_plugins(ui_widget::UiWidgetPlugin)
            .add_plugins(SvgIconPlugin)
            .add_plugins(FrontendRouterPlugin);

        app.add_plugins(source_label::SourceLabelPlugin)
            .add_plugins(PlayerStateCachePlugin)
            .add_plugins(catalog_refresh::CatalogRefreshPlugin)
            .add_plugins(PlaybackProjectionPlugin)
            .add_plugins(PlaybackDisplayClockPlugin)
            .add_plugins(UiUsesPlugin)
            .add_plugins(WidgetPlugin)
            .add_plugins(ObserverPlugin)
            .add_plugins(PopupPlugin)
            .add_plugins(assisted_activation::AssistedActivationPlugin)
            .add_plugins(UiLayoutPlugin)
            .add_plugins(view::connection::ConnectionPlugin)
            .add_plugins(view::setup::SetupViewPlugin)
            .add_plugins(view::post_activation_guide::PostActivationGuidePlugin)
            .add_plugins(view::blocking_error::BlockingErrorViewPlugin);
        zone_view_interests::install(app);
        crate::plugin::ui_update::install(app);
        info!("UIPlugin initialized");
    }
}
