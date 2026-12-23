//! Observer 插件
//!
//! 注册全局 Observer 系统

use bevy::prelude::*;

use crate::ui::view::library_detail::pending_play;

pub(crate) mod cache_actions;
pub mod play_library;
pub mod playback_failure;
pub(crate) mod source_sharing_hint;
pub mod warning_toast;

pub struct ObserverPlugin;
impl Plugin for ObserverPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<pending_play::RemoteLibraryAllSubtreePending>()
            .init_resource::<playback_failure::PlaybackFailureFeedbackState>()
            .init_resource::<warning_toast::StartupRevocationWarningDelivery>()
            .add_systems(
                Update,
                (
                    warning_toast::flush_startup_revocation_warning,
                    playback_failure::warn_on_current_zone_playback_error,
                ),
            )
            .add_observer(play_library::on_click_play_library)
            .add_observer(play_library::on_play_library)
            .add_observer(pending_play::on_remote_library_allsubtree_attempt_started)
            .add_observer(pending_play::on_remote_library_allsubtree_attempt_finished)
            .add_observer(source_sharing_hint::on_source_sharing_hint)
            .add_observer(warning_toast::on_warning_event);
        info!("ObserverPlugin initialized");
    }
}
