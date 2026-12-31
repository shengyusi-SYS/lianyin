//! Control replies and delivery observations belong to one output binding.
//! Replacing or retiring that binding moves all outstanding work together.
use super::{DeviceId, HashMap, PreciseLifecycleInstant, Uuid};
use crate::music_player::types::ExecutionLivenessGrant;
use lianyin_share::structs::request::{
    ExecutionLivenessAck, OutputLatencyFeedback, RenewZoneExecutionLivenessResponse as RenewalResponse,
};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct OutputRenewals(HashMap<DeviceId, OutputRenewal>);

#[derive(Default)]
struct OutputRenewal {
    // An ambiguous result can schedule another wake for the same request
    // even after the RPC has returned.
    request_id: Option<Uuid>,
    in_flight: bool,
    unproven: bool,
    // A control ambiguity and stalled media have different evidence. Neither
    // deadline proves that the output has stopped or released its resources.
    recovery_deadline: Option<PreciseLifecycleInstant>,
    delivery_gap: Option<DeliveryGap>,
}

struct DeliveryGap {
    accepted_end_us: i64,
    deadline: PreciseLifecycleInstant,
}

impl super::ZoneAudioHub {
    /// A control acknowledgement and its media observation use the same instant.
    pub(crate) fn accept_renewal(
        &mut self,
        id: &DeviceId,
        ack: ExecutionLivenessAck,
        published_end_us: Option<i64>,
    ) -> Result<bool, super::PreciseLivenessAckError> {
        let now = self.lifecycle_clock.now();
        let feedback = ack.latency;
        self.record_liveness_sample(id.clone(), ack, now)?;
        Ok(self.renewals.delivery_stalled(id, feedback, published_end_us, now))
    }
}

impl OutputRenewals {
    fn slot(&mut self, id: &str) -> &mut OutputRenewal {
        self.0.entry(id.to_owned()).or_default()
    }

    pub(crate) fn begin(&mut self, id: &str) -> Option<Uuid> {
        let slot = self.slot(id);
        if slot.in_flight {
            return None;
        }
        slot.in_flight = true;
        slot.request_id = Some(Uuid::now_v7());
        slot.request_id
    }

    pub(crate) fn request_id(&self, id: &str) -> Option<Uuid> {
        self.0.get(id)?.request_id
    }

    pub(crate) fn in_flight(&self, id: &str) -> bool {
        self.0.get(id).is_some_and(|slot| slot.in_flight)
    }

    pub(crate) fn finish(&mut self, id: &str) -> bool {
        self.0
            .get_mut(id)
            .is_some_and(|slot| std::mem::take(&mut slot.in_flight))
    }

    pub(crate) fn unproven(&self, id: &str) -> bool {
        self.0.get(id).is_some_and(|slot| slot.unproven)
    }

    pub(crate) fn mark_unproven(&mut self, id: &str) -> bool {
        !std::mem::replace(&mut self.slot(id).unproven, true)
    }

    /// A definite reply resolves uncertainty even if the device rejected the lease.
    /// It cannot prove progress on the media stream.
    pub(crate) fn finish_reply(&mut self, id: &str, reply: Option<&RenewalResponse>) -> bool {
        let Some(slot) = self.0.get_mut(id).filter(|slot| slot.in_flight) else {
            return false;
        };
        slot.in_flight = false;
        slot.unproven = reply.is_none();
        if reply.is_some() {
            slot.recovery_deadline = None;
        }
        true
    }

    pub(crate) fn recovery_deadline(&self, id: &str) -> Option<PreciseLifecycleInstant> {
        self.0.get(id)?.recovery_deadline
    }

    pub(super) fn begin_recovery(
        &mut self,
        id: &str,
        confirmed_expiry: PreciseLifecycleInstant,
    ) -> PreciseLifecycleInstant {
        *self.slot(id).recovery_deadline.get_or_insert(confirmed_expiry)
    }

    /// Sample only on a current binding's successful renewal. The next
    /// lease observation also drives recovery; this needs no separate timer.
    fn delivery_stalled(
        &mut self,
        id: &str,
        feedback: Option<OutputLatencyFeedback>,
        published_end_us: Option<i64>,
        now: PreciseLifecycleInstant,
    ) -> bool {
        let Some(slot) = self.0.get_mut(id) else { return false };
        let delivery = feedback.and_then(|sample| sample.delivery);
        let Some(delivery) = delivery.filter(|sample| {
            sample.playable_us == 0
                && published_end_us.is_some_and(|end| end.min(sample.observed_zone_us) > sample.accepted_end_us)
        }) else {
            slot.delivery_gap = None;
            return false;
        };
        if let Some(gap) = &slot.delivery_gap
            && gap.accepted_end_us == delivery.accepted_end_us
        {
            return now >= gap.deadline;
        }
        slot.delivery_gap = Some(DeliveryGap {
            accepted_end_us: delivery.accepted_end_us,
            deadline: now.saturating_add(Duration::from_millis(ExecutionLivenessGrant::TTL_MS)),
        });
        false
    }

    pub(super) fn pending(&self) -> impl Iterator<Item = &DeviceId> {
        self.0.iter().filter(|(_, slot)| slot.in_flight).map(|(id, _)| id)
    }

    #[cfg(test)]
    pub(super) fn unproven_ids(&self) -> impl Iterator<Item = &DeviceId> {
        self.0.iter().filter(|(_, slot)| slot.unproven).map(|(id, _)| id)
    }

    pub(super) fn retire(&mut self, id: &str, retiring: &mut Self) {
        if let Some((id, slot)) = self.0.remove_entry(id) {
            retiring.0.insert(id, slot);
        }
    }

    pub(crate) fn remove(&mut self, id: &str) {
        self.0.remove(id);
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::request::OutputDeliveryFeedback;

    #[test]
    fn output_delivery_needs_due_unaccepted_media_and_a_full_stall_window() {
        const WINDOW: u64 = ExecutionLivenessGrant::TTL_MS;
        let mut renewals = OutputRenewals::default();
        let id = "speaker";
        let sample = |accepted_end_us, observed_zone_us, playable_us| {
            Some(OutputLatencyFeedback {
                frame: None,
                muted: false,
                file_mix_lead_us: None,
                delivery: Some(OutputDeliveryFeedback {
                    observed_zone_us,
                    accepted_end_us,
                    playable_us,
                    available_us: 50_000,
                }),
            })
        };
        let stalled = sample(10_000, 12_000, 0);
        let sent = Some(20_000);
        renewals.begin(id).unwrap();
        // A dry callback before release, a waiting source and a drained
        // final fragment carry no proof of an interrupted transmission.
        for now in [0, WINDOW] {
            assert!(!renewals.delivery_stalled(id, sample(10_000, 9_000, 0), sent, now.into()));
            assert!(!renewals.delivery_stalled(id, stalled, None, now.into()));
            assert!(!renewals.delivery_stalled(id, stalled, Some(10_000), now.into()));
        }

        assert!(!renewals.delivery_stalled(id, stalled, sent, (2 * WINDOW).into()));
        assert!(!renewals.delivery_stalled(id, sample(10_000, 12_000, 100), sent, (3 * WINDOW).into()));
        assert!(!renewals.delivery_stalled(id, stalled, sent, (4 * WINDOW).into()));
        // Muting a late output changes audibility, not delivery. New
        // admissions keep it alive; a frozen admission still has a deadline.
        let muted = |end| sample(end, 18_000, 0).map(|sample| OutputLatencyFeedback { muted: true, ..sample });
        assert!(!renewals.delivery_stalled(id, muted(11_000), sent, (5 * WINDOW).into()));
        let progress = muted(12_000);
        assert!(!renewals.delivery_stalled(id, progress, sent, (6 * WINDOW).into()));
        // Successful control traffic alone cannot reset the media interval.
        assert!(renewals.finish_reply(id, Some(&RenewalResponse::Rejected)));
        renewals.begin(id).unwrap();
        assert!(renewals.delivery_stalled(id, progress, sent, (7 * WINDOW).into()));
        renewals.remove(id);
        renewals.begin(id).unwrap();
        assert!(!renewals.delivery_stalled(id, progress, sent, (8 * WINDOW).into()));
    }
}
