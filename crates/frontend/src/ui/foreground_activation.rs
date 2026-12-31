//! The startup inbox outlives setup and authority bootstrap. Playback, queue
//! editing and source selection stay with the ordinary file actions.
use super::{observer::file_actions, player_state_cache::PlayerStateCache};
use crate::{i18n::I18n, lifecycle::GuiLifecycleState, plugin::open_files::ForegroundInbox};
use bevy::prelude::*;
use lianyin_share::{frontend_wake::ForegroundActivation, structs::invoke::ResourceFileTarget};
use ui_widget::controls::toast::ShowToast;

/// Expose the window immediately, even when setup or startup is still visible.
/// Only submit once the initial authority publication has arrived. A published
/// empty authority is meaningful: selection_guard gives the normal Zone warning.
pub(crate) fn receive(
    mut commands: Commands,
    inbox: Res<ForegroundInbox>,
    mut pending: Local<Vec<ForegroundActivation>>,
    lifecycle: Option<Res<State<GuiLifecycleState>>>,
    cache: Option<Res<PlayerStateCache>>,
    i18n: Option<Res<I18n>>,
) {
    if inbox.drain_into(&mut pending) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        commands.trigger(crate::plugin::tray::BringToFront);
    }
    if pending.is_empty() || !lifecycle.is_some_and(|s| *s.get() == GuiLifecycleState::Activated) {
        return;
    }
    let (Some(cache), Some(i18n)) = (cache.as_deref(), i18n.as_deref()) else {
        return;
    };
    if cache.control_authority_snapshot.is_none() {
        return;
    }
    for activation in pending.drain(..) {
        if activation.files.is_empty() {
            commands.trigger(ShowToast::warning(i18n.t("opened-files-unavailable")));
            continue;
        }
        file_actions::play(
            &mut commands,
            Some(cache),
            i18n,
            ResourceFileTarget::Opened(activation),
            None,
        );
    }
}

#[cfg(test)]
#[tokio::test]
async fn foreground_activation_waits_for_setup_and_zone_then_submits_one_batch() {
    use crate::{invoke_sender::InvokeSender, plugin::AsyncTask};
    use lianyin_share::structs::{
        invoke::{Ivk, PlaybackReceipt},
        player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
    };

    let (tx, inbox) = crate::plugin::open_files::new_channel();
    let (tasks, received) = crossbeam_channel::unbounded();
    let mut app = App::new();
    app.insert_resource(inbox)
        .insert_resource(State::new(GuiLifecycleState::SetupHost))
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<PlayerStateCache>()
        .add_observer(move |mut event: On<AsyncTask>| tasks.send(event.0.take().unwrap()).unwrap())
        .add_systems(Update, receive);
    let files = vec![std::path::PathBuf::from("a song.wav"), "另一首.flac".into()];
    tx.send(ForegroundActivation {
        files: files.clone(),
        skipped_files: 0,
    })
    .unwrap();
    app.update();
    app.insert_resource(State::new(GuiLifecycleState::Activated));
    app.update();
    assert!(received.is_empty());

    let target = crate::zone_test_support::target("files");
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(target.host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active { target: target.clone() },
            summaries: vec![],
        });
    app.update();
    app.update();
    let (ivk_tx, mut invocations) = tokio::sync::mpsc::channel(1);
    let task = tokio::spawn(received.try_recv().unwrap()(InvokeSender { ivk_tx }));
    assert!(received.is_empty());
    let Ivk::Sequenced { request, .. } = invocations.recv().await.unwrap() else {
        panic!("expected ordered selection")
    };
    let Ivk::PlayResourceFile(reply, request) = *request else {
        panic!("expected file selection")
    };
    assert_eq!(request.guard.target, target);
    assert!(matches!(request.file, ResourceFileTarget::Opened(batch) if batch.files == files));
    reply
        .send(Ok(PlaybackReceipt::Prepared {
            zone_id: target.zone_id,
        }))
        .unwrap();
    task.await.unwrap().unwrap().apply(app.world_mut());
}
