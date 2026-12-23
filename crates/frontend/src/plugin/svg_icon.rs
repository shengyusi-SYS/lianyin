use std::sync::Arc;

use bevy::{asset::io::embedded::GetAssetServer, prelude::*, window::RequestRedraw};
use bevy_resvg::prelude::*;
use ui_widget::controls::toast::{ToastLevel, ToastStatusIcon};
use ui_widget::{ThemeTextColor, tokens};

use crate::plugin::ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst_now};

#[cfg(test)]
#[path = "svg_icon_raster_tests.rs"]
mod raster_tests;

/// 宏用于定义 SVG 图标
/// 用法: define_svg_icons! { 字段名 => "文件路径", ... }
macro_rules! define_svg_icons {
    ($($field:ident => $path:literal $(as $method:ident)?),* $(,)?) => {
        #[cfg(test)]
        const REGISTERED_ICON_FILENAMES: &[&str] = &[$($path),*];

        pub struct Icons {
            asset_server: AssetServer,
        }

        impl Icons {
            pub fn new(asset_server: AssetServer) -> Arc<Self> {
                Arc::new(Icons { asset_server })
            }

            $(
                pub fn $field(&self) -> UiSvg {
                    UiSvg(self.load(concat!("icons/", $path)))
                }

                $(
                    pub fn $method(&self) -> UiSvg {
                        UiSvg(self.load(concat!("icons/", $path)))
                    }
                )?
            )*

            fn load(&self, path: &'static str) -> Handle<SvgAsset> {
                self.load_from(self.asset_server.load_builder(), path)
            }

            fn load_from(&self, builder: bevy::asset::LoadBuilder<'_>, path: &'static str) -> Handle<SvgAsset> {
                if path == "icons/lianyin-icon.svg" {
                    builder.load(path)
                } else {
                    ui_widget::icon::load(builder, path)
                }
            }

            pub fn preload_all(&self, wake: &ui_widget::UiWake) -> Vec<Handle<SvgAsset>> {
                vec![
                    $(self.load_from(self.asset_server.load_builder().with_guard(wake.guard()), concat!("icons/", $path))),*
                ]
            }
        }
    };
}

// 使用宏定义所有 SVG 图标
// 与 icon.rs 保持同步，只是文件扩展名改为 .svg
define_svg_icons! {
    chevron_left => "chevron-left.svg",
    arrow_left => "arrow-left.svg",
    arrow_up_right => "arrow-up-right.svg",
    chevron_right => "chevron-right.svg",
    chevron_down => "chevron-down.svg",
    folder_plus => "folder-plus.svg",
    folder_sync => "folder-sync.svg",
    scan_line => "scan-line.svg",
    folder => "folder.svg",
    folder_tree => "folder-tree.svg",
    cloud => "cloud.svg",
    monitor_speaker => "monitor-speaker.svg",
    server => "server.svg",
    bookmark => "bookmark.svg",
    folder_open => "folder-open.svg",
    circle_ellipsis => "circle-ellipsis.svg",
    house => "house.svg",
    library_big => "library-big.svg",
    scroll_text => "scroll-text.svg",
    bolt => "bolt.svg",
    list => "list.svg",
    layout_grid => "layout-grid.svg",
    list_music => "list-music.svg",
    list_plus => "list-plus.svg",
    list_video => "list-video.svg",
    play => "play.svg",
    play_filled => "play-filled.svg",
    pause => "pause.svg",
    pause_filled => "pause-filled.svg",
    skip_forward => "skip-forward.svg",
    skip_back => "skip-back.svg",
    shuffle => "shuffle.svg",
    repeat_off => "repeat-off.svg",
    repeat => "repeat.svg",
    repeat_1 => "repeat-1.svg" as repeat_one,
    speaker => "speaker.svg" as playback_zone,
    headphones => "headphones.svg",
    volume_2 => "volume-2.svg",
    volume_x => "volume-x.svg",
    x=>"x.svg",
    power => "power.svg",
    check => "check.svg",
    search => "search.svg",
    upload => "upload.svg",
    heart => "heart.svg",
    heart_filled => "heart-filled.svg",
    pencil => "pencil.svg",
    trash_2 => "trash-2.svg" as trash,
    arrow_up_down => "arrow-up-down.svg" as sort,
    menu => "menu.svg",
    music => "music.svg",
    music_2 => "music-2.svg",
    lianyin_icon => "lianyin-icon.svg",
    disc_3 => "disc-3.svg",
    users => "users.svg",
    clock => "clock.svg",
    clock_3 => "clock-3.svg",
    // 设置页 & Zone 面板追加图标
    radio => "radio.svg",
    wifi => "wifi.svg",
    info => "info.svg",
    globe => "globe.svg",
    languages => "languages.svg",
    monitor => "monitor.svg",
    smartphone => "smartphone.svg",
    shield_check => "shield-check.svg",
    shield_x => "shield-x.svg",
    link => "link.svg",
    link_2 => "link-2.svg",
    unlink => "unlink.svg",
    signal => "signal.svg",
    share_2 => "share-2.svg",
    hard_drive => "hard-drive.svg",
    minus => "minus.svg",
    plus => "plus.svg",
    chevron_up => "chevron-up.svg",
    download => "download.svg",
    arrow_right_left => "arrow-right-left.svg",
    timer => "timer.svg",
    lock => "lock.svg",
    unlock => "unlock.svg",
    sliders_horizontal => "sliders-horizontal.svg",
    settings_2 => "settings-2.svg",
    settings => "settings.svg",
    refresh_cw => "refresh-cw.svg",
    playback_loading_ring => "playback-loading-ring.svg",
    key_round => "key-round.svg",
    user_plus => "user-plus.svg",
    user_check => "user-check.svg",
    user_round => "user-round.svg",
    log_in => "log-in.svg",
    external_link => "external-link.svg",
    zap => "zap.svg",
    triangle_alert => "triangle-alert.svg",
    loader_circle => "loader-circle.svg",
    eye => "eye.svg",
    palette => "palette.svg",
    pipette => "pipette.svg",
    copy => "copy.svg",
    qr_code => "qr-code.svg",
    square_check => "square-check.svg" as multi_select,
    ellipsis => "ellipsis.svg" as more,
    grip_vertical => "grip-vertical.svg",
    navigation => "navigation.svg",
    arrow_down_wide_narrow => "arrow-down-wide-narrow.svg",
    arrows_up_from_line => "arrows-up-from-line.svg",
    audio_lines => "audio-lines.svg",
}

pub type SvgIconsArc = Arc<Icons>;

#[derive(Resource)]
pub struct ResSvgIcons {
    pub icons: SvgIconsArc,
}

#[derive(Resource)]
struct PreloadedSvgIcons {
    _handles: Vec<Handle<SvgAsset>>,
}

pub struct SvgIconPlugin;
impl Plugin for SvgIconPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ui_widget::UiWake>();
        app.add_plugins((SvgPlugin, ui_widget::icon::IconColorPlugin));
        let asset_server = app.get_asset_server();
        let icons = Icons::new(asset_server.clone());
        let preloaded = icons.preload_all(app.world().resource::<ui_widget::UiWake>());
        let preloaded_count = preloaded.len();
        app.insert_resource(ResSvgIcons { icons })
            .insert_resource(PreloadedSvgIcons { _handles: preloaded })
            .add_observer(preserve_app_logo_colors)
            .add_observer(apply_toast_status_icon)
            // Raster results are installed in PostUpdate. Observe those final
            // changes before the host sleeps, including late asset completion.
            .add_systems(Last, request_redraw_on_svg_visibility_change);
        info!(preloaded_count, "SvgIconPlugin initialized");
    }
}

fn apply_toast_status_icon(
    trigger: On<Insert<ToastStatusIcon>>,
    status_icons: Query<&ToastStatusIcon>,
    icons: Res<ResSvgIcons>,
    mut commands: Commands,
) {
    let Ok(status_icon) = status_icons.get(trigger.entity) else {
        return;
    };

    let icon = match &status_icon.level {
        ToastLevel::Info | ToastLevel::Warning => icons.icons.info(),
        ToastLevel::Success => icons.icons.check(),
        ToastLevel::Danger => icons.icons.x(),
    };
    commands.entity(trigger.entity).despawn_children().with_child((
        Node {
            width: Val::Px(16.0),
            height: Val::Px(16.0),
            ..Default::default()
        },
        icon,
        SvgSize::auto(),
        // Keep the Toast's inherited body color from replacing its status color.
        bevy::app::PropagateOver::<TextColor>::default(),
        ThemeTextColor(toast_icon_color(&status_icon.level)),
    ));
}

fn toast_icon_color(level: &ToastLevel) -> ui_widget::ThemeToken {
    match level {
        ToastLevel::Info => tokens::COLOR_INFO,
        ToastLevel::Success => tokens::COLOR_SUCCESS,
        ToastLevel::Warning => tokens::COLOR_WARNING,
        ToastLevel::Danger => tokens::COLOR_DANGER,
    }
}

fn preserve_app_logo_colors(ev: On<Insert<UiSvg>>, icons: Query<&UiSvg>, mut commands: Commands) {
    let Ok(icon) = icons.get(ev.entity) else { return };
    if icon
        .0
        .path()
        .is_some_and(|path| path.path() == std::path::Path::new("icons/lianyin-icon.svg"))
    {
        commands.entity(ev.entity).insert((
            ui_widget::icon::PreserveIconColors,
            SvgColor(Color::WHITE),
            bevy::app::PropagateOver::<TextColor>::default(),
        ));
    }
}

fn request_redraw_on_svg_visibility_change(
    mut svg_events: MessageReader<AssetEvent<SvgAsset>>,
    svg_updates: Query<
        (),
        (
            With<UiSvg>,
            Or<(
                Added<UiSvg>,
                Changed<SvgColor>,
                Changed<SvgSize>,
                Changed<ImageNode>,
                Changed<ComputedNode>,
            )>,
        ),
    >,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let mut needs_redraw = !svg_updates.is_empty();
    for event in svg_events.read() {
        if matches!(
            event,
            AssetEvent::LoadedWithDependencies { .. } | AssetEvent::Modified { .. }
        ) {
            needs_redraw = true;
        }
    }
    if needs_redraw {
        request_ui_redraw_burst_now(&mut burst, &mut redraw, "svg-visibility-change");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_asset_manifest::critical_icons;

    #[test]
    fn critical_icons_covered_by_registry() {
        for icon in critical_icons() {
            let Some(filename) = icon.strip_prefix("icons/") else {
                panic!("CRITICAL_ICONS entry must start with 'icons/': {}", icon);
            };
            assert!(
                REGISTERED_ICON_FILENAMES.contains(&filename),
                "CRITICAL_ICONS '{}' is not registered in define_svg_icons!",
                icon
            );
        }
    }

    #[test]
    fn preload_all_keeps_one_handle_per_registered_icon() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(AssetPlugin::default());
        app.init_asset::<SvgAsset>();
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());

        assert_eq!(
            icons.preload_all(&ui_widget::UiWake::default()).len(),
            REGISTERED_ICON_FILENAMES.len()
        );
    }

    #[test]
    fn added_svg_ui_requests_redraw_even_when_asset_was_already_loaded() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_message::<AssetEvent<SvgAsset>>()
            .add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .add_systems(Update, request_redraw_on_svg_visibility_change);

        let mut reader = app.world_mut().resource_mut::<Messages<RequestRedraw>>().get_cursor();

        app.world_mut().spawn(UiSvg(Handle::<SvgAsset>::default()));
        app.update();

        let redraw_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();
        assert_eq!(redraw_count, 1);
        assert!(app.world().resource::<UiRedrawBurst>().is_active());
    }

    #[test]
    fn changed_svg_color_requests_redraw_for_rerendered_icon() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_message::<AssetEvent<SvgAsset>>()
            .add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .add_systems(Update, request_redraw_on_svg_visibility_change);

        let icon = app.world_mut().spawn(UiSvg(Handle::<SvgAsset>::default())).id();
        app.update();

        let mut reader = app.world_mut().resource_mut::<Messages<RequestRedraw>>().get_cursor();
        let _ = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();
        app.world_mut()
            .entity_mut(icon)
            .insert(SvgColor(Color::srgb(0.25, 0.5, 0.75)));
        app.update();

        let redraw_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();
        assert_eq!(redraw_count, 1);
    }

    #[test]
    fn inserted_svg_ui_uses_physical_auto_size_by_default() {
        let mut app = App::new();

        let icon = app.world_mut().spawn(UiSvg(Handle::<SvgAsset>::default())).id();

        assert_eq!(app.world().entity(icon).get::<SvgSize>(), Some(&SvgSize::auto()));
    }

    #[test]
    fn explicit_svg_scale_mode_is_preserved() {
        let mut app = App::new();

        let icon = app
            .world_mut()
            .spawn((UiSvg(Handle::<SvgAsset>::default()), SvgSize::original()))
            .id();

        assert_eq!(app.world().entity(icon).get::<SvgSize>(), Some(&SvgSize::original()));
    }
}
