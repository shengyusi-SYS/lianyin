//! Schedule each media interval once, before PCM broadcast or after Opus trimming.

use super::queue_depth::{PRECISE_MAX_PRODUCER_CATCH_UP_MS, PRECISE_MAX_START_LEAD_MS};
use std::ops::Range;

const RESET_GAP_US: i64 = PRECISE_MAX_PRODUCER_CATCH_UP_MS as i64 * 1_000;

#[derive(Clone, Copy, Default)]
pub(crate) struct FilePacing {
    pub(crate) mix_lead_us: i64,
    /// Absolute Zone end, including audio already sent but not yet admitted.
    pub(crate) refill_until_us: Option<i64>,
}

impl FilePacing {
    pub(crate) fn deadline(presentation_us: i64, lead_us: i64) -> i64 {
        presentation_us.saturating_sub(lead_us.min(PRECISE_MAX_START_LEAD_MS as i64 * 1_000))
    }
}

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

    pub(crate) fn deadline(&mut self, media: Range<i64>, now_us: i64, origin_us: Option<i64>, file: FilePacing) -> i64 {
        let paced = self
            .origin
            .map(|(start, wall)| wall.saturating_add(media.start.saturating_sub(start)))
            .filter(|deadline| now_us.saturating_sub(*deadline) <= RESET_GAP_US)
            .unwrap_or_else(|| {
                *self = Self::starting_at(media.start, now_us);
                now_us
            });
        let Some(origin) = origin_us else { return paced };
        let presentation = origin.saturating_add(media.start);
        if file.mix_lead_us <= 0 || presentation <= now_us {
            return paced;
        }
        if paced > now_us
            && file
                .refill_until_us
                .is_some_and(|until| origin.saturating_add(media.end) <= until)
        {
            // Keep the recovered lead at media speed. A later or missing
            // receipt must not cause a compensating pause in publication.
            *self = Self::starting_at(media.start, now_us);
            return now_us;
        }
        paced.min(FilePacing::deadline(presentation, file.mix_lead_us))
    }
}
