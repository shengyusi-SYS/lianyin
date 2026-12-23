pub(crate) const PRECISE_COMMIT_BUDGET_MS: u64 = 1_000;
// Cold remote clocks need ten probe samples before renderer admission. Keep
// preparation separate from commit/start lead and leave room for each reply.
pub(crate) const PRECISE_PREPARE_BUDGET_MS: u64 = 5_000;
#[cfg(not(feature = "local-preview"))]
pub(crate) const PRECISE_ATTACH_REQUEST_TIMEOUT_MS: u64 = 4_000;
pub(crate) const PRECISE_RENDERER_CLOCK_WAIT_MS: u64 = 3_000;
pub(crate) const PRECISE_START_SAFETY_MARGIN_MS: u64 = 250;
pub(crate) const PRECISE_PRODUCER_CHUNKS_PER_SECOND: usize = 50;
pub(crate) const PRECISE_PRODUCER_CHUNK_US: u64 = 1_000_000 / PRECISE_PRODUCER_CHUNKS_PER_SECOND as u64;
pub(crate) const PRECISE_MAX_RENDERER_CHUNK_FRAMES: usize = 96_000;
pub(crate) const PRECISE_MIN_RENDERER_SAMPLE_RATE_HZ: u32 = PRECISE_PRODUCER_CHUNKS_PER_SECOND as u32;
pub(crate) const PRECISE_MAX_RENDERER_SAMPLE_RATE_HZ: u32 =
    match (PRECISE_MAX_RENDERER_CHUNK_FRAMES as u32).checked_mul(PRECISE_PRODUCER_CHUNKS_PER_SECOND as u32) {
        Some(sample_rate_hz) => sample_rate_hz,
        None => panic!("precise renderer sample-rate domain overflow"),
    };
pub(crate) const PRECISE_MAX_PRODUCER_CATCH_UP_MS: u64 = 500;
pub(crate) const PRECISE_MAX_START_LEAD_MS: u64 = PRECISE_COMMIT_BUDGET_MS + PRECISE_START_SAFETY_MARGIN_MS;

pub(crate) fn precise_producer_chunk_frames(sample_rate_hz: u32) -> Option<usize> {
    if !(PRECISE_MIN_RENDERER_SAMPLE_RATE_HZ..=PRECISE_MAX_RENDERER_SAMPLE_RATE_HZ).contains(&sample_rate_hz) {
        return None;
    }
    let sample_rate_hz = usize::try_from(sample_rate_hz).ok()?;
    let frames = sample_rate_hz.checked_div(PRECISE_PRODUCER_CHUNKS_PER_SECOND)?;
    (frames > 0).then_some(frames)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QueueDepthInputs {
    pub base_buffer_ms: i64,
    pub zone_manual_delay_ms: f64,
    pub output_observed_latency_ms: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QueueDepthSnapshot {
    pub target_queue_depth_ms: i64,
    pub output_observed_latency_ms: f32,
}

impl QueueDepthInputs {
    pub fn fold(self) -> QueueDepthSnapshot {
        let target_queue_depth_ms = self.base_buffer_ms + self.zone_manual_delay_ms.max(0.0).round() as i64;

        QueueDepthSnapshot {
            target_queue_depth_ms,
            output_observed_latency_ms: self.output_observed_latency_ms,
        }
    }
}

impl QueueDepthSnapshot {
    #[allow(dead_code)]
    pub fn observed_playout_age_ms(&self, elapsed_since_chunk_start_ms: f64) -> f64 {
        elapsed_since_chunk_start_ms - self.target_queue_depth_ms as f64 + self.output_observed_latency_ms as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_latency_is_not_part_of_target_queue_depth_formula() {
        // output_observed_latency_ms is observation-only; it must not rewrite target_queue_depth_ms.
        // target = base + non-negative zone lead; probe stays out of the fold.
        let snapshot = QueueDepthInputs {
            base_buffer_ms: 1000,
            zone_manual_delay_ms: 0.0,
            output_observed_latency_ms: 999.0,
        }
        .fold();

        assert_eq!(
            snapshot.target_queue_depth_ms, 1000,
            "probe latency must not bleed into target_queue_depth_ms"
        );
        assert_eq!(snapshot.output_observed_latency_ms, 999.0);
    }

    #[test]
    fn queue_depth_fold_excludes_device_static_delay_from_target() {
        let snapshot = QueueDepthInputs {
            base_buffer_ms: 1000,
            zone_manual_delay_ms: 25.0,
            output_observed_latency_ms: 42.5,
        }
        .fold();

        assert_eq!(snapshot.target_queue_depth_ms, 1025);
        assert_eq!(snapshot.output_observed_latency_ms, 42.5);
    }

    #[test]
    fn queue_depth_fold_clamps_negative_manual_delays_to_zero() {
        let snapshot = QueueDepthInputs {
            base_buffer_ms: 500,
            zone_manual_delay_ms: -50.0,
            output_observed_latency_ms: 12.0,
        }
        .fold();

        assert_eq!(snapshot.target_queue_depth_ms, 500);
        assert_eq!(snapshot.output_observed_latency_ms, 12.0);
    }

    #[test]
    fn observed_age_uses_output_latency_without_rewriting_target_queue_depth() {
        let snapshot = QueueDepthInputs {
            base_buffer_ms: 1000,
            zone_manual_delay_ms: 0.0,
            output_observed_latency_ms: 31.0,
        }
        .fold();

        assert_eq!(snapshot.target_queue_depth_ms, 1000);
        assert_eq!(snapshot.observed_playout_age_ms(1_250.0), 281.0);
    }
}
