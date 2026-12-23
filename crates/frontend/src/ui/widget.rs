//! 可复用业务 UI 组件
//!
//! 与 `ui_widget` crate 的通用控件不同，此模块包含与 涟音 业务逻辑耦合的 UI 组件。
//!
//! # 组件一览
//!
//! | 组件 | 说明 |
//! |------|------|
//! | [`control_bar`] | 播放控制栏（桌面版，含封面、控制按钮、进度条、音量） |
//! | [`zone_popup`] | Zone 多播放区选择弹窗 |
//! | [`pooled_music_list`] | 池化虚拟滚动音乐列表（异步封面加载） |
//! | [`pooled_card_grid`] | 池化虚拟卡片网格（响应式布局） |
//! | [`card_grid`] | 通用 CSS Grid 卡片网格容器 |
//! | [`statistics`] | 统计信息显示（链式构建器） |
//! | [`lib_item`] | 音乐库卡片（带图标、计数、导航） |
//! | [`folder_browser`] | 文件夹浏览器 Overlay |

use bevy::prelude::*;

#[cfg(test)]
pub(crate) mod audio_entity;
pub(crate) mod audio_overlay;
pub(crate) mod audio_retention;
pub mod card_grid;
pub(crate) mod catalog_cover;
pub(crate) mod catalog_preview;
pub(crate) mod catalog_update_dialog;
pub mod control_bar;
pub(crate) mod cover_images;
pub(crate) mod current_music_like;
pub mod empty_state;
pub(crate) mod external_library_dialog;
pub mod folder_browser;
pub mod lib_item;
pub mod music_detail_dialog;
pub mod music_item_menu;
mod picker_dialog;
pub(crate) mod playback_cover;
pub mod pooled_card_grid;
pub mod pooled_music_list;
pub(crate) mod queue_options;
pub mod search_playlist_target_picker;
pub(crate) mod section_tabs;
pub(crate) mod setting_row;
pub mod sort_dialog;
pub mod statistics;
pub(crate) mod track_filter;
pub mod user_text_input;
pub mod zone_control_unit;
pub(crate) mod zone_members;
pub mod zone_popup;
pub(crate) mod zone_volume;

pub struct WidgetPlugin;
impl Plugin for WidgetPlugin {
    fn build(&self, app: &mut App) {
        zone_members::register(app);
        zone_volume::register(app);
        section_tabs::register(app);
        app.add_plugins(lib_item::WidgetLibItemPlugin)
            .add_plugins(audio_overlay::AudioOverlayPlugin)
            .add_plugins(catalog_update_dialog::CatalogUpdateDialogPlugin)
            .add_plugins(external_library_dialog::ExternalLibraryDialogPlugin)
            .add_plugins(control_bar::ControlBarPlugin)
            .add_plugins(pooled_card_grid::PooledCardGridPlugin)
            .add_plugins(pooled_music_list::PooledMusicListPlugin)
            .add_plugins(music_item_menu::MusicItemMenuPlugin)
            .add_plugins(music_detail_dialog::MusicDetailDialogPlugin)
            .add_plugins(search_playlist_target_picker::SearchPlaylistTargetPickerPlugin)
            .add_plugins(zone_popup::ZonePopupPlugin)
            .add_plugins(card_grid::CardGridPlugin)
            .add_plugins(folder_browser::FolderBrowserPlugin)
            .add_observer(sort_dialog::on_open_sort_dialog)
            .add_observer(super::view::songs::on_songs_sort_selected)
            .add_observer(super::view::home::on_home_search_sort_selected)
            .add_observer(super::view::card_directory::on_sort_selected)
            .add_observer(super::view::library_detail::on_library_detail_sort_selected)
            .add_observer(super::view::library_detail::on_remote_library_read_progress)
            .add_observer(super::view::playlist::on_playlist_sort_selected);
        info!("WidgetPlugin initialized");
    }
}
