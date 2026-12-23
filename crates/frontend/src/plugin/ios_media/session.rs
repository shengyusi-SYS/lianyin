//! Keeps the device manager's view of the iOS session current independently of playback intent.
use std::sync::Arc;

use lianyin_share::structs::invoke::{InvokeSenderTrait, ReportLocalAudioSessionInvoke};
use tokio::sync::Mutex;

use crate::invoke_sender::InvokeSender;

#[derive(Clone, Copy, Debug)]
pub(super) enum Trigger {
    Interrupted {
        was_suspended: bool,
    },
    Foreground,
    #[cfg(target_os = "ios")]
    Ended,
    #[cfg(target_os = "ios")]
    Play,
}

#[derive(Clone, Default)]
#[cfg_attr(target_os = "ios", derive(bevy::prelude::Resource))]
pub(crate) struct SessionRecovery {
    acknowledged_revision: Arc<Mutex<u64>>,
}

impl SessionRecovery {
    async fn reconcile(
        &self,
        sender: &InvokeSender,
        observation: ReportLocalAudioSessionInvoke,
        trigger: Trigger,
        is_active: impl FnOnce() -> bool,
        activate: impl AsyncFnOnce(u64) -> anyhow::Result<ReportLocalAudioSessionInvoke>,
    ) -> anyhow::Result<()> {
        // The device manager retires the previous route on interruption before
        // rebuilding it. Serialize those reports and only advance after acknowledgement.
        let mut acknowledged = self.acknowledged_revision.lock().await;
        Self::report(sender, observation, &mut acknowledged).await?;
        if observation.available || observation.revision < *acknowledged {
            return Ok(());
        }
        let should_activate = match trigger {
            Trigger::Interrupted { was_suspended } => was_suspended && is_active(),
            _ => true,
        };
        if should_activate {
            tracing::debug!(
                ?trigger,
                revision = observation.revision,
                "checking iOS audio-session activation"
            );
            let restored = activate(observation.revision).await?;
            Self::report(sender, restored, &mut acknowledged).await?;
        }
        Ok(())
    }

    async fn report(
        sender: &InvokeSender,
        observation: ReportLocalAudioSessionInvoke,
        acknowledged: &mut u64,
    ) -> anyhow::Result<()> {
        if observation.revision > *acknowledged {
            sender.report_local_audio_session(observation).await?;
            *acknowledged = observation.revision;
            tracing::info!(
                revision = observation.revision,
                available = observation.available,
                "device manager acknowledged iOS audio-session availability"
            );
        }
        Ok(())
    }
}

#[cfg(target_os = "ios")]
impl SessionRecovery {
    pub(crate) fn needs_recovery(&self) -> bool {
        let current = current_observation();
        !current.available || self.needs_delivery(current.revision)
    }

    fn needs_delivery(&self, revision: u64) -> bool {
        revision != 0
            && self
                .acknowledged_revision
                .try_lock()
                .map_or(true, |acknowledged| revision > *acknowledged)
    }

    pub(super) async fn run(
        &self,
        sender: &InvokeSender,
        observation: ReportLocalAudioSessionInvoke,
        trigger: Trigger,
    ) {
        use crate::application_visibility::{ActivityVisibility, current_visibility};

        let result = self
            .reconcile(
                sender,
                observation,
                trigger,
                || current_visibility() == ActivityVisibility::Visible,
                async |revision| {
                    Ok(session_observation(
                        tokio::task::spawn_blocking(move || lianyin_media::ios::try_restore(revision)).await??,
                    ))
                },
            )
            .await;
        if let Err(error) = result {
            tracing::warn!(%error, ?trigger, revision = observation.revision, "iOS audio-session reconciliation failed");
            if self.needs_delivery(current_observation().revision) {
                // Explicit Play or a later lifecycle event can also deliver a pending revision.
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let mut acknowledged = self.acknowledged_revision.lock().await;
                if let Err(error) = Self::report(sender, current_observation(), &mut acknowledged).await {
                    tracing::warn!(%error, "iOS audio-session availability retry failed");
                }
            }
        }
    }

    pub(super) async fn prepare_for_play(&self, sender: &InvokeSender) {
        // Admission recovery precedes the existing guarded Play. The Zone
        // decides whether it can play through its other outputs if this one fails.
        self.run(sender, current_observation(), Trigger::Play).await;
    }
}

#[cfg(target_os = "ios")]
pub(super) fn session_observation(
    observation: lianyin_media::ios::SessionAvailability,
) -> ReportLocalAudioSessionInvoke {
    ReportLocalAudioSessionInvoke {
        revision: observation.revision,
        available: observation.available,
    }
}

#[cfg(target_os = "ios")]
pub(super) fn current_observation() -> ReportLocalAudioSessionInvoke {
    session_observation(lianyin_media::ios::current_availability())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::invoke::Ivk;
    use tokio::sync::mpsc;

    const INITIAL: ReportLocalAudioSessionInvoke = ReportLocalAudioSessionInvoke {
        revision: 0,
        available: true,
    };
    const INTERRUPTED: ReportLocalAudioSessionInvoke = ReportLocalAudioSessionInvoke {
        revision: 3,
        available: false,
    };
    const RESTORED: ReportLocalAudioSessionInvoke = ReportLocalAudioSessionInvoke {
        revision: 4,
        available: true,
    };

    #[tokio::test]
    async fn ios_audio_session_delayed_suspension_recovers_after_foreground_notification() {
        let (ivk_tx, mut requests) = mpsc::channel(2);
        let sender = InvokeSender { ivk_tx };
        let recovery = SessionRecovery::default();
        let (result, reports) = tokio::join!(
            async move {
                recovery
                    .reconcile(
                        &sender,
                        INITIAL,
                        Trigger::Foreground,
                        || true,
                        async |_| panic!("an initial available session needs no activation"),
                    )
                    .await?;
                recovery
                    .reconcile(
                        &sender,
                        INTERRUPTED,
                        Trigger::Interrupted { was_suspended: true },
                        || true,
                        async |revision| {
                            assert_eq!(revision, INTERRUPTED.revision);
                            Ok(RESTORED)
                        },
                    )
                    .await
            },
            async {
                let mut reports = Vec::new();
                while let Some(request) = requests.recv().await {
                    let Ivk::ReportLocalAudioSession(reply, observation) = request else {
                        panic!("recovering availability must not request playback");
                    };
                    reports.push(observation);
                    reply.send(Ok(())).unwrap();
                }
                reports
            },
        );
        result.unwrap();
        assert_eq!(reports, [INTERRUPTED, RESTORED]);
    }

    #[tokio::test]
    async fn ios_audio_session_republishes_unacknowledged_restore_without_activating_again() {
        let (ivk_tx, mut requests) = mpsc::channel(2);
        let sender = InvokeSender { ivk_tx };
        let recovery = SessionRecovery::default();
        let (result, reports) = tokio::join!(
            async move {
                let first = recovery
                    .reconcile(
                        &sender,
                        INTERRUPTED,
                        Trigger::Foreground,
                        || true,
                        async |_| Ok(RESTORED),
                    )
                    .await;
                assert!(first.is_err());
                recovery
                    .reconcile(
                        &sender,
                        RESTORED,
                        Trigger::Foreground,
                        || true,
                        async |_| {
                            panic!("session is already active");
                        },
                    )
                    .await
            },
            async {
                let mut reports = Vec::new();
                let mut failed_restore = false;
                while let Some(request) = requests.recv().await {
                    let Ivk::ReportLocalAudioSession(reply, observation) = request else {
                        panic!("only session availability is reported");
                    };
                    reports.push(observation);
                    if observation == RESTORED {
                        if !failed_restore {
                            failed_restore = true;
                            reply.send(Err(anyhow::anyhow!("temporary delivery failure"))).unwrap();
                            continue;
                        }
                    }
                    reply.send(Ok(())).unwrap();
                }
                reports
            },
        );
        result.unwrap();
        assert_eq!(reports, [INTERRUPTED, RESTORED, RESTORED]);
    }
}
