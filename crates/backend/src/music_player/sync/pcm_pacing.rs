//! Schedule PCM delivery against media time and the consumer's presentation deadline.

use super::queue_depth::PRECISE_MAX_PRODUCER_CATCH_UP_MS;

const RESET_GAP_US: i64 = PRECISE_MAX_PRODUCER_CATCH_UP_MS as i64 * 1_000;

#[derive(Default)]
pub(crate) struct PcmPacer {
    origin: Option<(i64, i64)>,
}

impl PcmPacer {
    pub(crate) fn starting_at(media_us: i64, wall_us: i64) -> Self {
        Self {
            origin: Some((media_us, wall_us)),
        }
    }

    pub(crate) fn deadline(&mut self, media_us: i64, now_us: i64, consumer_deadline_us: Option<i64>) -> i64 {
        let paced = self
            .origin
            .map(|(media, wall)| wall.saturating_add(media_us.saturating_sub(media)))
            .filter(|deadline| now_us.saturating_sub(*deadline) <= RESET_GAP_US)
            .unwrap_or_else(|| {
                *self = Self::starting_at(media_us, now_us);
                now_us
            });
        consumer_deadline_us.map_or(paced, |deadline| paced.min(deadline))
    }
}
