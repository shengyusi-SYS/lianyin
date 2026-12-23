//! 音乐库目录行、主页摘要和首次使用引导的音乐库预览。

mod actions;
mod cover;
#[cfg(test)]
mod stats_tests;
mod variants;

pub(crate) use cover::library_cover_bundle;
pub(crate) use variants::{
    catalog_library_copy, catalog_library_details_label, catalog_library_row, patch_local_library_card,
};

use crate::plugin::svg_icon::{ResSvgIcons, SvgIconsArc};
use bevy::prelude::*;
use lianyin_share::structs::library::LibraryMeta;

#[derive(Component)]
pub struct UiLibraryItem {
    pub meta: LibraryMeta,
    /// 远程设备 endpoint_id（本地库为 None）
    pub endpoint_id: Option<String>,
}

#[derive(Component)]
struct CatalogLibraryOpen;

#[derive(Component, Clone, PartialEq, Eq)]
pub(crate) struct RemoteLibraryStats(pub lianyin_share::structs::library::LibraryStats);

pub struct WidgetLibItemPlugin;
impl Plugin for WidgetLibItemPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<super::cover_images::CoverImagesPlugin>() {
            app.add_plugins(super::cover_images::CoverImagesPlugin);
        }
        app.add_systems(Startup, |mut commands: Commands, res_icons: Res<ResSvgIcons>| {
            let widget_dir_item = WidgetLibItem {
                icons: res_icons.icons.clone(),
            };
            commands.insert_resource(widget_dir_item);
        })
        .init_resource::<cover::LibItemCoverChannel>()
        .add_systems(
            Update,
            (cover::spawn_cover_load_tasks, cover::handle_cover_load_results).chain(),
        )
        .add_observer(actions::open_lib_item)
        .add_observer(cover::on_covers_downloaded);
        info!("WidgetLibItemPlugin initialized");
    }
}

#[derive(Resource)]
pub struct WidgetLibItem {
    icons: SvgIconsArc,
}

#[cfg(test)]
impl WidgetLibItem {
    pub(crate) fn for_test(icons: SvgIconsArc) -> Self {
        Self { icons }
    }
}
