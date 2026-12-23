use anyhow::Result;
use lianyin_share::structs::{invoke::InvokeSenderTrait, zone_control::ZoneEntryIntent};

use crate::invoke_sender::InvokeSender;

use super::types::{DropReason, PositionContext, SystemMediaCommand, mapped_action_for_command, resolve_command};
use lianyin_share::structs::invoke::{
    PlaybackAuthorityGuard, SystemMediaTransportCommand, SystemMediaTransportInvoke, SystemMediaTransportOutcome,
};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchOutcome {
    Sent {
        mapped_action: &'static str,
    },
    Dropped {
        mapped_action: &'static str,
        reason: DropReason,
    },
}

pub async fn dispatch_system_media_command(
    ivk: &InvokeSender,
    guard: PlaybackAuthorityGuard,
    entry: Option<ZoneEntryIntent>,
    command: SystemMediaCommand,
    position_ctx: Option<PositionContext>,
) -> Result<DispatchOutcome> {
    let mapped_action = mapped_action_for_command(&command);
    use super::types::ResolvedSystemMediaAction as Action;
    let command = match resolve_command(&guard.target.zone_id, command, position_ctx) {
        Action::Play { .. } => SystemMediaTransportCommand::Play,
        Action::Pause { .. } => SystemMediaTransportCommand::Pause,
        Action::Toggle { .. } => SystemMediaTransportCommand::Toggle,
        Action::Stop { .. } => SystemMediaTransportCommand::Stop,
        Action::Next { .. } => SystemMediaTransportCommand::Next,
        Action::Previous { .. } => SystemMediaTransportCommand::Previous,
        Action::Seek { position_ms, .. } => SystemMediaTransportCommand::SeekTo { position_ms, entry },
        Action::Drop { reason } => return Ok(DispatchOutcome::Dropped { mapped_action, reason }),
    };
    dispatch_guarded_system_media_command(ivk, Uuid::now_v7(), guard, command).await
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::invoke::Ivk;
    use tokio::sync::mpsc;
    use tokio::time::{Duration, timeout};

    use super::*;

    fn guard() -> PlaybackAuthorityGuard {
        PlaybackAuthorityGuard {
            target: crate::zone_test_support::target("zone-a"),
            remote: None,
            control_authority_revision: 9,
            authority_phase: lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active,
        }
    }

    fn test_invoke_sender() -> (InvokeSender, mpsc::Receiver<Ivk>) {
        let (tx, rx) = mpsc::channel(1);
        (InvokeSender { ivk_tx: tx }, rx)
    }

    #[tokio::test]
    async fn system_media_dispatch_sends_play_zone_invoke() {
        let (ivk, mut rx) = test_invoke_sender();
        let task = tokio::spawn(async move {
            dispatch_system_media_command(&ivk, guard(), None, SystemMediaCommand::Play, None).await
        });

        let Some(Ivk::SystemMediaTransport(reply_tx, params)) = rx.recv().await else {
            panic!("expected PlayZone invoke");
        };
        assert_eq!(params.guard.target.zone_id, "zone-a");
        let _ = reply_tx.send(Ok(SystemMediaTransportOutcome::Accepted));

        let outcome = task.await.expect("dispatch task panicked").expect("dispatch failed");
        assert_eq!(
            outcome,
            DispatchOutcome::Sent {
                mapped_action: "play_zone",
            }
        );
    }

    #[tokio::test]
    async fn system_media_dispatch_resolves_relative_seek_before_dispatch() {
        let (ivk, mut rx) = test_invoke_sender();
        let task = tokio::spawn(async move {
            dispatch_system_media_command(
                &ivk,
                guard(),
                None,
                SystemMediaCommand::SeekBy { delta_ms: 15_000 },
                Some(PositionContext {
                    can_seek: true,
                    current_ms: 5_000,
                    total_ms: Some(10_000),
                }),
            )
            .await
        });

        let Some(Ivk::SystemMediaTransport(reply_tx, params)) = rx.recv().await else {
            panic!("expected SeekMusic invoke");
        };
        assert_eq!(params.guard.target.zone_id, "zone-a");
        assert_eq!(
            params.command,
            SystemMediaTransportCommand::SeekTo {
                position_ms: 10_000,
                entry: None
            }
        );
        let _ = reply_tx.send(Ok(SystemMediaTransportOutcome::Accepted));

        let outcome = task.await.expect("dispatch task panicked").expect("dispatch failed");
        assert_eq!(
            outcome,
            DispatchOutcome::Sent {
                mapped_action: "seek_music",
            }
        );
    }

    #[tokio::test]
    async fn system_media_dispatch_drops_relative_seek_without_position() {
        let (ivk, mut rx) = test_invoke_sender();
        let outcome = dispatch_system_media_command(
            &ivk,
            guard(),
            None,
            SystemMediaCommand::SeekBy { delta_ms: 10_000 },
            None,
        )
        .await
        .expect("dispatch failed");

        assert_eq!(
            outcome,
            DispatchOutcome::Dropped {
                mapped_action: "seek_music",
                reason: DropReason::MissingPosition,
            }
        );
        assert!(timeout(Duration::from_millis(50), rx.recv()).await.is_err());
    }

    // JUSTIFY(default/T1): capture-sender contract uses one in-memory Invoke channel.
    #[tokio::test]
    async fn system_media_dispatch_guarded_path_sends_exactly_one_transport_invoke() {
        use lianyin_share::structs::invoke::{
            PlaybackAuthorityGuard, SystemMediaTransportCommand, SystemMediaTransportInvoke,
            SystemMediaTransportOutcome,
        };
        use lianyin_share::structs::player_state::AuthorityLifecyclePhase;

        let (ivk, mut rx) = test_invoke_sender();
        let command_id = uuid::Uuid::now_v7();
        let guard = PlaybackAuthorityGuard {
            control_authority_revision: 9,
            target: crate::zone_test_support::target("zone-a"),
            remote: None,
            authority_phase: AuthorityLifecyclePhase::Active,
        };
        let expected_guard = guard.clone();
        let task = tokio::spawn(async move {
            dispatch_guarded_system_media_command(&ivk, command_id, guard, SystemMediaTransportCommand::Play).await
        });
        let Some(Ivk::SystemMediaTransport(
            reply_tx,
            SystemMediaTransportInvoke {
                command_id: sent,
                guard,
                command,
            },
        )) = rx.recv().await
        else {
            panic!("expected SystemMediaTransport invoke");
        };
        assert_eq!(sent, command_id);
        assert_eq!(guard, expected_guard);
        assert_eq!(command, SystemMediaTransportCommand::Play);
        reply_tx.send(Ok(SystemMediaTransportOutcome::Accepted)).unwrap();
        assert!(matches!(task.await.unwrap().unwrap(), DispatchOutcome::Sent { .. }));
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty | tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
    }
}

pub async fn dispatch_guarded_system_media_command(
    ivk: &InvokeSender,
    command_id: Uuid,
    guard: PlaybackAuthorityGuard,
    command: SystemMediaTransportCommand,
) -> Result<DispatchOutcome> {
    let mapped_action = match command {
        SystemMediaTransportCommand::Play => "play_zone",
        SystemMediaTransportCommand::Pause => "pause_zone",
        SystemMediaTransportCommand::Toggle => "switch_play_pause_music",
        SystemMediaTransportCommand::Stop => "stop_zone",
        SystemMediaTransportCommand::Next => "next_music",
        SystemMediaTransportCommand::Previous => "prev_music",
        SystemMediaTransportCommand::SeekTo { .. } => "seek_music",
    };
    match ivk
        .system_media_transport(SystemMediaTransportInvoke {
            command_id,
            guard,
            command,
        })
        .await?
    {
        SystemMediaTransportOutcome::Accepted => Ok(DispatchOutcome::Sent { mapped_action }),
        SystemMediaTransportOutcome::Rejected { reason } => Ok(DispatchOutcome::Dropped {
            mapped_action,
            reason: reason.into(),
        }),
    }
}
