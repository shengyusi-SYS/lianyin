//! UI 响应式数据绑定

use bevy::prelude::*;

pub mod scan_count;

pub struct UiUsesPlugin;
impl Plugin for UiUsesPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(scan_count::on_scan_progress);
        info!("UiUsesPlugin initialized");
    }
}
