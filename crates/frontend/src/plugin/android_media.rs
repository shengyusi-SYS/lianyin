//! Android 媒体控制 Plugin：JNI 桥接 + MediaSession 状态同步。
//!
//! 通过 ProxyPlayer (SimpleBasePlayer) 将 Rust 侧播放状态反映到 Android MediaSession，
//! 实现通知栏/锁屏/蓝牙/媒体键控制。

mod cache;
mod init;
mod java_bridge;
mod jni_callbacks;
pub(crate) mod publish_token;
mod state_sync;

use bevy::app::{App, Plugin, Startup};
use bevy::ecs::schedule::IntoScheduleConfigs;

pub use init::dismiss_splash;
pub use state_sync::sync_player_state_background;
pub use state_sync::{
    sync_control_authority_background, sync_shared_observation_background, sync_zone_sync_background,
};
pub use state_sync::{sync_music_metadata_background, sync_remote_covers_downloaded_background};

pub struct AndroidMediaPlugin;

impl Plugin for AndroidMediaPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, (init::init_android_media, init::init_media_statics).chain());
    }
}
