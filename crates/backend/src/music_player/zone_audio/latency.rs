//! Per-output eligibility while a configured Zone has a manual source-to-output budget.

use lianyin_share::structs::request::{OutputLatencyFeedback, OutputPlaybackBudget};
use std::{collections::BTreeMap, num::NonZeroU32, time::Duration};
use uuid::Uuid;

use crate::music_player::sync::queue_depth::{PRECISE_MAX_START_LEAD_MS, PRECISE_PRODUCER_CHUNKS_PER_SECOND};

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
pub(crate) struct OutputLatency {
    attempt_id: Uuid,
    reported_muted: Option<bool>,
    requested: Option<OutputPlaybackBudget>,
    policy: OutputBudgetState,
    last_sample: Option<(i64, Option<OutputPlaybackBudget>)>,
    file_mix_lead_us: Option<u32>,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum OutputBudgetState {
    #[default]
    Unconfirmed,
    Manual,
    Automatic,
}

/// The Zone requests the policy and projects the state reported by each renderer.
#[derive(Default)]
pub(crate) struct ZoneOutputLatency {
    execution: Option<Uuid>,
    limit: Option<NonZeroU32>,
    outputs: BTreeMap<String, OutputLatency>,
}

impl ZoneOutputLatency {
    pub(crate) fn file_mix_lead_us(&self, participants: &[String]) -> i64 {
        participants
            .iter()
            .filter_map(|id| self.outputs.get(id))
            .filter(|output| output.reported_muted != Some(true))
            .filter_map(|output| output.file_mix_lead_us)
            .max()
            .map_or(0, i64::from)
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
    pub(crate) fn manual_budget_may_be_active(&self) -> bool {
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

    pub(crate) fn can_present(&self, limit: Option<NonZeroU32>, participants: &[String]) -> bool {
        participants
            .iter()
            .any(|id| match self.outputs.get(id).and_then(|gate| gate.reported_muted) {
                Some(muted) => !muted,
                None => limit.is_none(),
            })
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
        assert_eq!(zone.file_mix_lead_us(&ids), 60_000);
        feed(&mut zone, "b", false);
        assert!(zone.muted_outputs().is_empty());
        assert_eq!(zone.file_mix_lead_us(&ids), 200_000);
        feed(&mut zone, "b", true);
        bind(&mut zone, 4);
        assert!(zone.muted_outputs().is_empty(), "the new output has its own evidence");
        assert_eq!(zone.file_mix_lead_us(&ids), 60_000);
        zone.bind(execution, &ids, None, |id| {
            Some(Uuid::from_u128(if id == "a" { 2 } else { 4 }))
        });
        assert_eq!(zone.budget_request("a"), Some(OutputPlaybackBudget::Automatic));
        assert_eq!(zone.budget_request("b"), Some(OutputPlaybackBudget::Automatic));
    }
}
