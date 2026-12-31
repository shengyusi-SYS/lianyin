//! One reserved output, from source preparation to its device receipt.
//! The owning admission decides whether to wait, hand off, or clear it.
use super::super::seek_output::SeekOutputOffer;
use super::outputs::ReservedTarget;
use super::*;
use crate::music_player::actors::local_device::OutputFile;
use crate::music_player::types::{
    FileSupplyInput, OutputClock, PreciseAttachError, PreciseOutputSettings, PreciseTransportRole,
};
use lianyin_share::structs::transport_profile::TransportProfileMetadata;
use std::time::{Duration, Instant};

impl PreciseOutputContext {
    pub(super) fn open_output(
        &self,
        target: &ReservedTarget,
        prepare_audio: bool,
    ) -> impl Future<Output = Result<PreciseAttachReceipt, PreciseAttachError>> + Send + 'static + use<> {
        OutputAttach {
            actor: target.actor.clone(),
            reservation: target.reservation.clone(),
            identity: target.identity.clone(),
            manager: self.manager.clone(),
            zone: self.zone.clone(),
            metadata: self.timeline.transport_metadata.clone(),
            settings: PreciseOutputSettings::new(
                self.delays[&target.id],
                self.queue_depth_ms,
                self.settings.channel_maps.get(&target.id).cloned(),
            ),
            supply: self.supply.clone(),
            seek: self.seek_outputs.get(&target.id).cloned(),
            deadline_ms: self.deadline_ms,
        }
        .run(prepare_audio)
    }
}

// The wait can move between admissions. Own only this output and its source.
struct OutputAttach {
    actor: ActorRef<LocalDeviceMessage>,
    reservation: PreciseOutputReservation,
    identity: RuntimeBindingIdentity,
    manager: ActorRef<DeviceManagerMessage>,
    zone: ActorRef<ZoneMessage>,
    supply: BackgroundSupply,
    metadata: TransportProfileMetadata,
    settings: PreciseOutputSettings,
    deadline_ms: u64,
    seek: Option<Arc<SeekOutputOffer>>,
}

impl OutputAttach {
    fn remaining(&self) -> Result<Duration, PreciseAttachError> {
        Zone::remaining_precise_commit_budget(self.deadline_ms).ok_or(PreciseAttachError::LeaseExpired)
    }

    async fn prepare_role(
        &self,
        prepare_audio: bool,
        reuse_output_from: Option<uuid::Uuid>,
        admission_cancel: Option<CancellationToken>,
    ) -> Result<PreciseTransportRole, PreciseAttachError> {
        match &self.supply {
            BackgroundSupply::Pcm { sender, .. } => Ok(PreciseTransportRole::ZoneBroadcastConsumer {
                broadcast_sender: sender.clone(),
                defer_start: prepare_audio,
            }),
            BackgroundSupply::File {
                source,
                track,
                position_ms,
                overlays,
            } => {
                let input = FileSupplyInput::for_track(source.source.clone(), track, *position_ms);
                let scope = self.reservation.output_scope();
                let prepared = if scope.is_local() {
                    OutputFile::prepare_for(
                        &self.actor,
                        scope,
                        self.reservation.execution(),
                        input.clone(),
                        &self.metadata,
                        reuse_output_from,
                        source.take_local(*position_ms),
                    )
                    .await?
                } else {
                    None
                };
                Ok(PreciseTransportRole::File {
                    input,
                    clock: OutputClock::Zone,
                    overlays: Some(overlays.clone()),
                    prepared,
                    admission_cancel,
                    defer_start: true,
                })
            }
        }
    }

    /// The wait owns cancellation, so a group can transfer a file opening to
    /// a joining member without tying it to the lifetime of the group request.
    async fn run(self, prepare_audio: bool) -> Result<PreciseAttachReceipt, PreciseAttachError> {
        let scope = self.reservation.output_scope();
        let execution = self.reservation.execution();
        let source_preparation = Instant::now();
        let reuse_output_from = self
            .seek
            .as_ref()
            .and_then(|offer| offer.execution_for(&self.actor, scope));
        let cancellation =
            (!scope.is_local() && matches!(self.supply, BackgroundSupply::File { .. })).then(CancellationToken::new);
        let _cancel = cancellation.clone().map(CancellationToken::drop_guard);
        let transport_role = tokio::time::timeout(
            self.remaining()?,
            self.prepare_role(prepare_audio, reuse_output_from, cancellation),
        )
        .await
        .map_err(|_| PreciseAttachError::LeaseExpired)??;
        let mut budget = self.remaining()?;
        if scope.is_local() {
            // File preparation has finished here. On a remote output it runs on the peer.
            budget = budget.min(Duration::from_millis(PRECISE_PREPARE_BUDGET_MS));
        } else {
            self.actor
                .cast(LocalDeviceMessage::SetRemoteZoneRef { zone_ref: self.zone })
                .map_err(|_| PreciseAttachError::LeaseExpired)?;
        }
        let attach_started = Instant::now();
        let mut receipt = self
            .actor
            .call(
                |reply| LocalDeviceMessage::AttachZoneStream {
                    session_id: scope.session_id(),
                    output_scope: scope.clone(),
                    stream_id: execution.stream_id,
                    generation: execution.generation,
                    participant_epoch: execution.participant_epoch,
                    runtime_binding_identity: self.identity,
                    reservation_manager: self.manager,
                    output_reservation: self.reservation.clone(),
                    transport_role,
                    transport_metadata: self.metadata,
                    settings: self.settings,
                    reuse_output_from,
                    reply,
                },
                Some(budget),
            )
            .await
            .map_err(|_| {
                tracing::debug!(reason = "actor_call_failed", "Precise Attach attempt did not return");
                PreciseAttachError::LeaseExpired
            })?
            .success_or(PreciseAttachError::LeaseExpired)??;
        if scope.is_local() {
            receipt.control_round_trip_us = u32::try_from(attach_started.elapsed().as_micros()).ok();
        }
        if let Some(offer) = self.seek
            && reuse_output_from.is_some()
        {
            tracing::debug!(
                event = "precise_seek_output_prepared",
                stream_id = %execution.stream_id,
                source_role_us = attach_started.duration_since(source_preparation).as_micros() as u64,
                attachment_us = attach_started.elapsed().as_micros() as u64,
                control_round_trip_us = ?receipt.control_round_trip_us,
                "Seek output is ready for scheduling"
            );
            offer.claim_finished();
        }
        Ok(receipt)
    }
}
