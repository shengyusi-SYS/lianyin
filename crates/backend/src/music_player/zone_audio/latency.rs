//! Project each active output’s timing and capacity into the Zone’s existing publication schedule.

use lianyin_share::structs::request::{OutputDeliveryFeedback, OutputLatencyFeedback, OutputPlaybackBudget};
use std::{collections::BTreeMap, num::NonZeroU32, time::Duration};
use uuid::Uuid;

use super::FileMix;
use crate::music_player::sync::pcm_pacing::FilePacing;
use crate::music_player::sync::queue_depth::{
    PRECISE_MAX_PRODUCER_CATCH_UP_MS, PRECISE_MAX_START_LEAD_MS, PRECISE_PRODUCER_CHUNKS_PER_SECOND,
};

const CHUNK_MS: u64 = 1_000 / PRECISE_PRODUCER_CHUNKS_PER_SECOND as u64;

/// Keep enough time to transport a chunk; reserve another chunk for the output.
pub(crate) fn producer_lead_ms(limit: NonZeroU32) -> u64 {
    u64::from(limit.get())
        .saturating_sub(2 * CHUNK_MS)
        .clamp(CHUNK_MS, PRECISE_MAX_START_LEAD_MS)
}

/// The RPC deadline stays independent of the user's audio budget.
pub(crate) fn start_lead_ms(limit: NonZeroU32, source_age_ms: Option<u64>, attach_round_trip_ms: u64) -> u64 {
    let control_lead = attach_round_trip_ms.saturating_mul(3).saturating_add(2 * CHUNK_MS);
    // A newly connected source can supply audio before its clock is synchronized.
    // Use only the control window until the age of its prepared audio is known.
    let available = source_age_ms.map_or(0, |age| producer_lead_ms(limit).saturating_sub(age));
    available.max(control_lead).min(PRECISE_MAX_START_LEAD_MS)
}

pub(crate) fn observation_period(limit: Option<NonZeroU32>) -> Duration {
    let ms = limit.map_or(1_000, |limit| (u64::from(limit.get()) / 4).clamp(4 * CHUNK_MS, 1_000));
    Duration::from_millis(ms)
}

#[derive(Default, Debug, Clone)]
struct OutputLatency {
    attempt_id: Uuid,
    reported_muted: Option<bool>,
    requested: Option<OutputPlaybackBudget>,
    policy: OutputBudgetState,
    last_sample: Option<(i64, Option<OutputPlaybackBudget>)>,
    file_mix_lead_us: Option<u32>,
    delivery: Option<OutputDeliveryFeedback>,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum OutputBudgetState {
    #[default]
    Unconfirmed,
    Manual,
    Automatic,
}

impl OutputLatency {
    /// Anchor capacity at this output's last admission so in-flight audio
    /// counts only once, even after starts with a large prepared prefix.
    fn refill_until_us(&self, now_us: i64, target_us: i64) -> Option<i64> {
        let sample = self.delivery?;
        let age = now_us.checked_sub(sample.observed_zone_us)?;
        let lifetime = 2 * observation_period(None).as_micros() as i64;
        if !(0..lifetime).contains(&age) {
            return None;
        }
        let remaining = (i64::from(sample.playable_us) - age).max(0);
        let target = target_us.min(PRECISE_MAX_START_LEAD_MS as i64 * 1_000);
        let refill = (target - remaining)
            .min(i64::from(sample.available_us))
            .min(PRECISE_MAX_PRODUCER_CATCH_UP_MS as i64 * 1_000);
        if refill <= 0 {
            return None;
        }
        let through = sample
            .accepted_end_us
            .saturating_add(refill)
            .min(now_us.saturating_add(target))
            .min(sample.observed_zone_us.saturating_add(lifetime));
        (through > now_us).then_some(through)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ProducerTiming {
    pub(crate) limit: Option<NonZeroU32>,
    pub(crate) presenting: bool,
    pub(crate) carry_source_time: bool,
    pub(crate) file: FilePacing,
}

impl Default for ProducerTiming {
    fn default() -> Self {
        Self {
            limit: None,
            presenting: true,
            carry_source_time: false,
            file: FilePacing::default(),
        }
    }
}

impl ProducerTiming {
    /// Only a file that actually waited may move its next unpublished interval.
    /// Keep the original schedule while the output can still render it.
    pub(crate) fn file_resume_delay_us(self, next_us: i64, now_us: i64) -> i64 {
        use crate::music_player::sync::file_overlay::{FILE_RENDER_LEAD_US, file_send_lead_us};

        let limit_us = self.limit.map_or(PRECISE_MAX_START_LEAD_MS, producer_lead_ms) as i64 * 1_000;
        let lead = self.file.mix_lead_us.max(FILE_RENDER_LEAD_US);
        if now_us < FilePacing::deadline(next_us, lead.min(limit_us)) {
            return 0;
        }
        now_us
            .saturating_add(file_send_lead_us(lead).min(limit_us))
            .saturating_sub(next_us)
    }

    /// The same eligibility applies to the prepared prefix and subsequent blocks.
    pub(crate) fn read_ahead(self, mix: Option<FileMix>) -> Option<FilePacing> {
        if self.limit.is_some() {
            return None;
        }
        Some(match mix? {
            FileMix::Background => self.file,
            FileMix::WithOverlay => FilePacing {
                refill_until_us: None,
                ..self.file
            },
        })
    }
}

/// The Zone requests the policy and projects the state reported by each renderer.
#[derive(Default)]
pub(crate) struct ZoneOutputLatency {
    execution: Option<Uuid>,
    limit: Option<NonZeroU32>,
    outputs: BTreeMap<String, OutputLatency>,
    file_depth_us: i64,
}

impl ZoneOutputLatency {
    pub(crate) fn set_file_depth_us(&mut self, depth_us: i64) {
        self.file_depth_us = depth_us;
    }

    /// Take one snapshot for the producer and the RAW overlay bus. The user
    /// setting may change before all renderers have acknowledged the new budget.
    pub(crate) fn producer_timing(
        &self,
        participants: &[String],
        limit: Option<NonZeroU32>,
        now_us: i64,
    ) -> ProducerTiming {
        let mut timing = ProducerTiming {
            limit,
            carry_source_time: limit.is_some() || self.manual_budget_may_be_active(),
            presenting: false,
            file: FilePacing::default(),
        };
        let can_refill = self.limit.is_none() && self.file_depth_us > 0;
        for id in participants {
            let output = self.outputs.get(id);
            let muted = output.and_then(|output| output.reported_muted);
            timing.presenting |= !muted.unwrap_or(limit.is_some());
            let Some(output) = output.filter(|_| muted != Some(true)) else {
                continue;
            };
            let Some(lead) = output.file_mix_lead_us.map(i64::from) else {
                continue;
            };
            timing.file.mix_lead_us = timing.file.mix_lead_us.max(lead);
            if can_refill {
                let target = self.file_depth_us.saturating_add(lead);
                let through = output.refill_until_us(now_us, target);
                timing.file.refill_until_us = timing.file.refill_until_us.max(through);
            }
        }
        timing
    }

    /// A prepared device can report timing while held silent until the common start.
    pub(crate) fn record_prepared_file_lead(&mut self, id: &str, lead_us: Option<u32>) {
        if let Some(output) = self.outputs.get_mut(id) {
            output.file_mix_lead_us = lead_us;
        }
    }

    /// Returns whether a topology or settings change altered the sampling period.
    pub(crate) fn bind(
        &mut self,
        execution: Uuid,
        participants: &[String],
        limit: Option<NonZeroU32>,
        attempt_for: impl Fn(&str) -> Option<Uuid>,
    ) -> bool {
        let period_changed = observation_period(self.limit) != observation_period(limit);
        self.limit = limit;
        if self.execution != Some(execution) {
            self.outputs.clear();
            self.file_depth_us = 0;
            self.execution = Some(execution);
        }
        self.outputs
            .retain(|id, gate| participants.contains(id) && attempt_for(id) == Some(gate.attempt_id));
        for id in participants {
            if let Some(attempt_id) = attempt_for(id) {
                self.outputs.entry(id.clone()).or_insert_with(|| OutputLatency {
                    attempt_id,
                    ..Default::default()
                });
            }
        }
        period_changed
    }

    pub(crate) fn budget_request(&mut self, id: &str) -> Option<OutputPlaybackBudget> {
        let gate = self.outputs.get_mut(id)?;
        let policy = self
            .limit
            .map_or(OutputPlaybackBudget::Automatic, OutputPlaybackBudget::Milliseconds);
        if policy == OutputPlaybackBudget::Automatic && gate.policy == OutputBudgetState::Automatic {
            return None;
        }
        if matches!(policy, OutputPlaybackBudget::Milliseconds(_)) {
            gate.policy = OutputBudgetState::Manual;
        }
        gate.requested = Some(policy);
        Some(policy)
    }

    /// A sent manual policy can take effect before its reply reaches the Zone.
    /// Only confirmation of Automatic clears the need for source timestamps.
    fn manual_budget_may_be_active(&self) -> bool {
        self.outputs
            .values()
            .any(|gate| gate.policy == OutputBudgetState::Manual)
    }

    pub(crate) fn muted_outputs(&self) -> Vec<String> {
        self.outputs
            .iter()
            .filter(|(_, gate)| gate.reported_muted == Some(true))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(crate) fn is_muted(&self, id: &str) -> bool {
        self.outputs
            .get(id)
            .is_some_and(|gate| gate.reported_muted == Some(true))
    }

    pub(crate) fn acknowledge(
        &mut self,
        id: &str,
        feedback: Option<OutputLatencyFeedback>,
        now_us: i64,
        origin_at: impl FnOnce(i64) -> Option<i64>,
    ) {
        let Some(gate) = self.outputs.get_mut(id) else {
            return;
        };
        let requested = gate.requested.take();
        gate.delivery = feedback.and_then(|sample| sample.delivery);
        let Some(feedback) = feedback else { return };
        if requested == Some(OutputPlaybackBudget::Automatic) {
            gate.policy = OutputBudgetState::Automatic;
        }
        let changed = gate.reported_muted.replace(feedback.muted) != Some(feedback.muted);
        gate.file_mix_lead_us = feedback.file_mix_lead_us;
        if requested.is_none() && !changed {
            return;
        }
        let budget = match gate.policy {
            OutputBudgetState::Manual => self.limit.map(OutputPlaybackBudget::Milliseconds),
            OutputBudgetState::Automatic => Some(OutputPlaybackBudget::Automatic),
            OutputBudgetState::Unconfirmed => None,
        };
        if !changed
            && gate
                .last_sample
                .is_some_and(|(at, previous)| budget == previous && now_us.saturating_sub(at) < 1_000_000)
        {
            return;
        }
        gate.last_sample = Some((now_us, budget));
        let source_to_output_us = feedback.frame.and_then(|frame| {
            let max_age_us = 2 * observation_period(self.limit).as_micros() as i64;
            if now_us.saturating_sub(frame.observed_zone_us) > max_age_us {
                return None;
            }
            frame.presented_zone_us.checked_sub(origin_at(frame.media_zone_us)?)
        });
        if let Some(execution) = self.execution {
            use crate::music_player::quality::{self, QualityEvent};
            quality::record(
                QualityEvent::OutputTiming {
                    execution,
                    attempt: gate.attempt_id,
                    output_id: id.to_owned(),
                    budget,
                    feedback,
                    source_to_output_us,
                },
                false,
            );
        }
        tracing::trace!(target: "lianyin::sync_diagnostics", event = "zone_output_source_age",
            output = id, ?source_to_output_us, ?budget, "Measured source-to-output delay");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::audio_input::ZoneLatencyLimit;

    #[test]
    fn zone_total_latency_only_schedules_a_manual_budget_for_multiple_configured_outputs() {
        let ms = NonZeroU32::new(200).unwrap();
        let limit = ZoneLatencyLimit::Milliseconds(ms);
        assert_eq!(ZoneLatencyLimit::Auto.for_outputs(2), None);
        assert_eq!(limit.for_outputs(1), None);
        assert_eq!(limit.for_outputs(2), Some(ms));
        assert!(start_lead_ms(ms, Some(60), 2) < start_lead_ms(ms, Some(0), 2));
        assert_eq!(start_lead_ms(ms, None, 2), start_lead_ms(ms, Some(300), 2));
        assert!(start_lead_ms(ms, None, 2) >= 2 * CHUNK_MS);
    }

    #[test]
    fn file_refill_is_bounded_by_the_fresh_admission_on_each_output() {
        let participants = ["a".to_owned(), "b".to_owned()];
        let execution = Uuid::from_u128(1);
        let mut zone = ZoneOutputLatency::default();
        let bind = |zone: &mut ZoneOutputLatency, a| {
            zone.bind(execution, &participants, None, |id| {
                Some(Uuid::from_u128(if id == "a" { a } else { 3 }))
            })
        };
        bind(&mut zone, 2);
        zone.set_file_depth_us(1_000_000);
        let sample = |available_us| {
            Some(OutputLatencyFeedback {
                muted: false,
                frame: None,
                file_mix_lead_us: Some(60_000),
                delivery: Some(OutputDeliveryFeedback {
                    observed_zone_us: 1_000_000,
                    accepted_end_us: 1_850_000,
                    playable_us: 800_000,
                    available_us,
                }),
            })
        };
        zone.acknowledge("a", sample(450_000), 1_100_000, |_| None);
        zone.acknowledge("b", sample(0), 1_100_000, |_| None);
        // Consumption since observation leaves 700 ms. Refill to 1,060 ms,
        // bounded by the presentation deadline even with spare capacity.
        let refill = |now| zone.producer_timing(&participants, None, now).file.refill_until_us;
        assert_eq!(refill(1_100_000), Some(2_160_000));
        assert_eq!(refill(3_000_000), None);
        zone.acknowledge("a", sample(100_000), 1_100_000, |_| None);
        assert_eq!(
            zone.producer_timing(&participants, None, 1_100_000)
                .file
                .refill_until_us,
            Some(1_950_000)
        );
        bind(&mut zone, 4);
        assert_eq!(
            zone.producer_timing(&participants, None, 1_100_000)
                .file
                .refill_until_us,
            None
        );
    }

    #[test]
    fn zone_total_latency_tracks_each_renderer_until_its_own_binding_is_replaced() {
        let limit = NonZeroU32::new(200);
        let mut zone = ZoneOutputLatency::default();
        let ids = ["a".to_owned(), "b".to_owned()];
        let execution = Uuid::from_u128(1);
        let bind = |zone: &mut ZoneOutputLatency, b| {
            zone.bind(execution, &ids, limit, |id| {
                Some(Uuid::from_u128(if id == "a" { 2 } else { b }))
            });
        };
        bind(&mut zone, 3);
        let feed = |zone: &mut ZoneOutputLatency, id: &str, muted| {
            assert_eq!(zone.budget_request(id), limit.map(OutputPlaybackBudget::Milliseconds));
            zone.acknowledge(
                id,
                Some(OutputLatencyFeedback {
                    delivery: None,
                    muted,
                    frame: None,
                    file_mix_lead_us: Some(if id == "a" { 60_000 } else { 200_000 }),
                }),
                0,
                |_| None,
            );
        };
        feed(&mut zone, "a", false);
        feed(&mut zone, "b", true);
        assert_eq!(zone.muted_outputs(), ["b"]);
        assert_eq!(zone.producer_timing(&ids, limit, 0).file.mix_lead_us, 60_000);
        feed(&mut zone, "b", false);
        assert!(zone.muted_outputs().is_empty());
        assert_eq!(zone.producer_timing(&ids, limit, 0).file.mix_lead_us, 200_000);
        feed(&mut zone, "b", true);
        bind(&mut zone, 4);
        assert!(zone.muted_outputs().is_empty(), "the new output has its own evidence");
        assert_eq!(zone.producer_timing(&ids, limit, 0).file.mix_lead_us, 60_000);
        zone.bind(execution, &ids, None, |id| {
            Some(Uuid::from_u128(if id == "a" { 2 } else { 4 }))
        });
        assert_eq!(zone.budget_request("a"), Some(OutputPlaybackBudget::Automatic));
        assert_eq!(zone.budget_request("b"), Some(OutputPlaybackBudget::Automatic));
    }
}
