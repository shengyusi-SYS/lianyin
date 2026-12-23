//! iOS consumes backend facts without waiting for a Bevy rendering frame.
#[cfg(target_os = "ios")]
mod native;
mod runtime;
#[cfg(any(target_os = "ios", test))]
mod session;

#[cfg(target_os = "ios")]
pub(crate) use runtime::Runtime;
#[cfg(target_os = "ios")]
pub(crate) use session::SessionRecovery;

/// An explicit foreground Play may retry a legacy interruption without Ended.
/// Preserve the clicked authority; activation itself never selects or plays a Zone.
#[cfg(target_os = "ios")]
pub(crate) async fn play_after_interruption(
    recovery: &SessionRecovery,
    sender: &crate::invoke_sender::InvokeSender,
    expected: lianyin_share::structs::invoke::PlaybackAuthorityGuard,
) -> anyhow::Result<()> {
    use super::system_media::{DispatchOutcome, dispatch_guarded_system_media_command};
    use lianyin_share::structs::invoke::{InvokeSenderTrait, SystemMediaTransportCommand};
    recovery.prepare_for_play(sender).await;
    let current = sender.get_current_playback_control().await?;
    let command = SystemMediaTransportCommand::Play;
    let guard = current.guard;
    anyhow::ensure!(
        guard == expected,
        "playback authority changed during audio-session recovery"
    );
    match dispatch_guarded_system_media_command(sender, uuid::Uuid::now_v7(), guard, command).await? {
        DispatchOutcome::Sent { .. } => Ok(()),
        DispatchOutcome::Dropped { reason, .. } => anyhow::bail!("playback request rejected: {reason:?}"),
    }
}

#[cfg(target_os = "ios")]
pub(crate) fn install(app: &mut bevy::app::App, runtime: std::sync::Arc<Runtime>) {
    app.insert_resource(runtime.session_recovery.clone());
    app.add_systems(bevy::app::Startup, move |world: &mut bevy::prelude::World| {
        native::install(world, runtime.clone());
    });
}
