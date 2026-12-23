//! Recent producer-side progress. Real-time callbacks never access these windows.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const PROGRESS_CAPACITY: usize = 256;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ProgressPoint<T> {
    pub(crate) at: Instant,
    pub(crate) value: T,
}

/// Writers can miss a sample when an observer is reading. Neither side waits.
pub(crate) struct ProgressWindow<T>(Mutex<VecDeque<ProgressPoint<T>>>);

impl<T: Copy> Default for ProgressWindow<T> {
    fn default() -> Self {
        Self(Mutex::new(VecDeque::with_capacity(PROGRESS_CAPACITY)))
    }
}

impl<T: Copy> ProgressWindow<T> {
    pub(crate) fn record(&self, value: T) {
        if let Some(mut points) = self.0.try_lock() {
            if points.len() == PROGRESS_CAPACITY {
                points.pop_front();
            }
            points.push_back(ProgressPoint {
                at: Instant::now(),
                value,
            });
        }
    }

    pub(crate) fn at_or_before(&self, at: Instant) -> Option<ProgressPoint<T>> {
        let points = self.0.try_lock()?;
        points.iter().rev().find(|point| point.at <= at).copied()
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AdmissionProgress {
    pub(crate) media_us: i64,
    pub(crate) queued_frames: usize,
    /// Exclusive end of this block. A full queue rejected the attempt.
    pub(crate) accepted_end_us: Option<i64>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SupplyAtUnderrun {
    pub(crate) decoded_frames: Option<u64>,
    pub(crate) decode_age: Option<Duration>,
    pub(crate) admission: Option<AdmissionProgress>,
    pub(crate) admission_age: Option<Duration>,
    pub(crate) input_finished: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_at_an_underrun_excludes_later_recovery() {
        let window = ProgressWindow::default();
        let gap = Instant::now();
        window.0.lock().extend([
            ProgressPoint {
                at: gap - Duration::from_millis(20),
                value: 480,
            },
            ProgressPoint {
                at: gap + Duration::from_millis(2),
                value: 960,
            },
        ]);
        assert_eq!(window.at_or_before(gap).unwrap().value, 480);
        assert!(window.at_or_before(gap - Duration::from_millis(30)).is_none());

        let busy = window.0.lock();
        assert!(window.at_or_before(gap).is_none());
        window.record(1_440);
        assert_eq!(busy.len(), 2);
    }
}
