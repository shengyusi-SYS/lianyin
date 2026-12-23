//! Transfers a scoped route binding after its native callback has returned the old media.

use super::*;
use sendspin::audio::synced_player::{OutputRetirement, RetainedOutputStream};

pub(in crate::music_player::sendspin_adapter) struct RetiredOutput {
    pub(in crate::music_player::sendspin_adapter) media_boundary_us: Option<i64>,
    pub(in crate::music_player::sendspin_adapter) stream: Option<RetainedLeasedStream>,
}

/// An open native stream and the invalidated lease that guards its release.
/// Only an already acquired replacement can take the stream.
pub(in crate::music_player::sendspin_adapter) struct RetainedLeasedStream {
    finalizer: LeasedRouteFinalizer,
    stream: Option<RetainedOutputStream>,
    media_retired: TerminalAck,
    release_ack: Option<TerminalAck>,
}

impl RetainedLeasedStream {
    pub(in crate::music_player::sendspin_adapter) fn is_open(&self) -> bool {
        self.stream.is_some()
    }

    pub(crate) fn device_format(&self) -> &cpal::SupportedStreamConfig {
        self.stream
            .as_ref()
            .expect("retained output owns its stream")
            .device_format()
    }

    pub(in crate::music_player::sendspin_adapter) fn take_for(
        &mut self,
        prepared: &PreparedOutputLease,
    ) -> Result<RetainedOutputStream, OpenError> {
        if !Arc::ptr_eq(&self.finalizer.route, &prepared.route) {
            return Err(OpenError::StaleGeneration);
        }
        lock_route(&self.finalizer.route)?
            .transfer_retired_media(&self.finalizer.binding, prepared.slot.binding(), self.media_retired)
            .map_err(map_route_error)?;
        // The replacement lease is now responsible for the same stream.
        self.finalizer.phase = LeasedRoutePhase::BindingReleased;
        Ok(self.stream.take().expect("retained output transfers once"))
    }

    pub(in crate::music_player::sendspin_adapter) fn was_transferred(&self) -> bool {
        self.stream.is_none() && self.release_ack.is_none()
    }

    pub(in crate::music_player::sendspin_adapter) fn release(&mut self) -> Result<(), OpenError> {
        if let Some(stream) = self.stream.take() {
            self.release_ack = Some(stream.release());
        }
        if self.finalizer.phase() == LeasedRoutePhase::Invalidated {
            // Route-wide invalidation can take ownership while media is retired.
            let owner = lock_route(&self.finalizer.route)?
                .invalidate_for_teardown(&self.finalizer.binding)
                .map_err(map_route_error)?;
            self.finalizer.invalidation_owner = Some(owner);
            let ack = self.release_ack.expect("closed retained stream has terminal proof");
            self.finalizer
                .record_final_ack(ack)
                .map_err(probe_finalization_open_error)?;
        }
        if self.finalizer.phase() == LeasedRoutePhase::FinalAcked {
            self.finalizer
                .release_cleanup()
                .map_err(probe_finalization_open_error)?;
        }
        Ok(())
    }
}

impl Drop for RetainedLeasedStream {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            tracing::error!(%error, "retained output lease cleanup failed");
        }
    }
}

impl LeasedSyncedOutput {
    pub(in crate::music_player::sendspin_adapter) fn retire_for_seek(
        &mut self,
        deadline: Instant,
    ) -> Result<RetiredOutput, OpenError> {
        if self.finalizer.phase() != LeasedRoutePhase::Active || self.finalizer.binding.output_scope().is_none() {
            return Err(OpenError::StaleGeneration);
        }
        if let Some(mut watch) = self.terminal_watch.take() {
            watch.cancel();
        }
        self.finalizer.invalidate().map_err(probe_finalization_open_error)?;
        if self.finalizer.invalidation_owner == Some(OutputInvalidationOwner::RouteBarrier) {
            self.teardown()?;
            let media_boundary_us = self.player.media_boundary_us().ok().flatten();
            return Ok(RetiredOutput {
                media_boundary_us,
                stream: None,
            });
        }
        match self.player.retire_output(deadline) {
            OutputRetirement::Retained {
                media_boundary_us,
                stream,
                finalization,
            } => {
                // The old player can still report its retirement, but only the returned
                // handle may transfer or release the invalidated hardware lease.
                let finalizer = LeasedRouteFinalizer {
                    phase: std::mem::replace(&mut self.finalizer.phase, LeasedRoutePhase::BindingReleased),
                    route: Arc::clone(&self.finalizer.route),
                    binding: self.finalizer.binding.clone(),
                    invalidation_owner: self.finalizer.invalidation_owner,
                    #[cfg(test)]
                    hardwareless: self.finalizer.hardwareless,
                };
                Ok(RetiredOutput {
                    media_boundary_us,
                    stream: Some(RetainedLeasedStream {
                        finalizer,
                        stream: Some(stream),
                        media_retired: finalization.ack,
                        release_ack: None,
                    }),
                })
            }
            OutputRetirement::Finalized {
                media_boundary_us,
                outcome,
            } => {
                self.finalizer.record_terminal_outcome(&outcome)?;
                self.finalizer
                    .release_cleanup()
                    .map_err(probe_finalization_open_error)?;
                Ok(RetiredOutput {
                    media_boundary_us,
                    stream: None,
                })
            }
        }
    }
}
