use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use sendspin::sync::{Clock, ClockHealthSnapshot, ClockSync, ClockUpdateOutcome};

use crate::music_player::sync::{monotonic_clock::monotonic_usec, queue_depth::PRECISE_START_SAFETY_MARGIN_MS};

/// Local PCM timestamps and scheduled starts already belong to this clock.
/// A fresh Sendspin DefaultClock has a different epoch on Windows/macOS and
/// a different OS clock source on Linux; zero offset cannot bridge them.
static NEXT_CLOCK_DIAGNOSTIC_ID: AtomicU64 = AtomicU64::new(1);

struct ZoneClock;

impl Clock for ZoneClock {
    fn now_micros(&self) -> i64 {
        monotonic_usec()
    }
}

/// The single Sendspin clock-filter owner for one endpoint/Zone clock session.
pub(crate) struct CanonicalEndpointClock {
    clock: Arc<dyn Clock>,
    same_clock: bool,
    local_delta_us: i64,
    diagnostic_id: u64,
    sync: Arc<Mutex<ClockSync>>,
    session_epoch: Arc<AtomicU64>,
}

impl std::fmt::Debug for CanonicalEndpointClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CanonicalEndpointClock")
            .field("sync", &self.sync)
            .field("session_epoch", &self.session_epoch)
            .finish_non_exhaustive()
    }
}

impl CanonicalEndpointClock {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self::with_clock(clock, false)
    }

    fn with_clock(clock: Arc<dyn Clock>, same_clock: bool) -> Self {
        let sync = if same_clock {
            ClockSync::new_same_clock(Arc::clone(&clock))
        } else {
            ClockSync::new(Arc::clone(&clock))
        };
        let before = clock.now_micros();
        Self {
            sync: Arc::new(Mutex::new(sync)),
            local_delta_us: monotonic_usec().saturating_sub(before),
            clock,
            same_clock,
            diagnostic_id: NEXT_CLOCK_DIAGNOSTIC_ID.fetch_add(1, Ordering::Relaxed),
            session_epoch: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Only compare elapsed time on this machine. A suspended renderer clock
    /// can leave a perfectly fresh-looking estimate in the previous epoch.
    pub(crate) fn suspend_gap_us(&mut self) -> Option<i64> {
        if self.same_clock {
            return None;
        }
        let before = self.clock.now_micros();
        let continuous = monotonic_usec();
        let after = self.clock.now_micros();
        // Bracket the continuous reading so preemption cannot look like sleep.
        let lower = continuous.saturating_sub(after);
        let previous_upper = std::mem::replace(&mut self.local_delta_us, continuous.saturating_sub(before));
        let gap = lower.saturating_sub(previous_upper);
        (gap > PRECISE_START_SAFETY_MARGIN_MS as i64 * 1_000).then_some(gap)
    }

    pub(crate) fn capability(&self) -> EndpointClockCapability {
        EndpointClockCapability {
            diagnostic_id: self.diagnostic_id,
            sync: Arc::clone(&self.sync),
            session_epoch: Arc::clone(&self.session_epoch),
            captured_epoch: self.session_epoch.load(Ordering::Acquire),
        }
    }

    /// Borrow the exact canonical owner used by the Sendspin renderer.
    #[cfg(test)]
    pub(crate) fn clock_sync(&self) -> Arc<Mutex<ClockSync>> {
        Arc::clone(&self.sync)
    }

    /// Fence every previously minted capability before replacing the session owner.
    pub(crate) fn reset_session(&mut self) -> EndpointClockCapability {
        self.session_epoch.fetch_add(1, Ordering::AcqRel);
        // A running renderer holds the raw Arc, not the epoch-checked capability.
        self.sync.lock().reset();
        let sync = if self.same_clock {
            ClockSync::new_same_clock(Arc::clone(&self.clock))
        } else {
            ClockSync::new(Arc::clone(&self.clock))
        };
        self.sync = Arc::new(Mutex::new(sync));
        self.capability()
    }

    pub(crate) fn new_local_zone_session() -> Self {
        Self::with_clock(Arc::new(ZoneClock), true)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum ClockCapabilityError {
    #[error("clock capability belongs to a stale session")]
    StaleSession,
}

#[derive(Clone, Debug)]
pub(crate) struct EndpointClockCapability {
    diagnostic_id: u64,
    sync: Arc<Mutex<ClockSync>>,
    session_epoch: Arc<AtomicU64>,
    captured_epoch: u64,
}

impl EndpointClockCapability {
    pub(crate) fn diagnostic_id(&self) -> u64 {
        self.diagnostic_id
    }

    pub(crate) fn validate(&self) -> Result<(), ClockCapabilityError> {
        (self.session_epoch.load(Ordering::Acquire) == self.captured_epoch)
            .then_some(())
            .ok_or(ClockCapabilityError::StaleSession)
    }

    pub(crate) fn begin_probe(&self) -> Result<i64, ClockCapabilityError> {
        self.validate()?;
        let clock = self.sync.lock().clock();
        self.validate()?;
        Ok(clock.now_micros())
    }

    pub(crate) fn now_endpoint_us(&self) -> Result<i64, ClockCapabilityError> {
        self.begin_probe()
    }

    pub(crate) fn zone_now_us(&self) -> Result<Option<i64>, ClockCapabilityError> {
        let now = self.now_endpoint_us()?;
        self.endpoint_to_zone_us(now)
    }

    #[cfg(test)]
    pub(crate) fn complete_probe(
        &self,
        t1_endpoint_us: i64,
        t2_zone_us: i64,
        t3_zone_us: i64,
    ) -> Result<ClockUpdateOutcome, ClockCapabilityError> {
        self.validate()?;
        let mut sync = self.sync.lock();
        self.validate()?;
        let t4_endpoint_us = sync.clock().now_micros();
        Ok(sync.update(t1_endpoint_us, t2_zone_us, t3_zone_us, t4_endpoint_us))
    }

    pub(crate) fn update(
        &self,
        t1_endpoint_us: i64,
        t2_zone_us: i64,
        t3_zone_us: i64,
        t4_endpoint_us: i64,
    ) -> Result<ClockUpdateOutcome, ClockCapabilityError> {
        self.validate()?;
        let mut sync = self.sync.lock();
        self.validate()?;
        // Detailed probe capture is opt-in; keep the normal update path unchanged.
        if !tracing::enabled!(target: "lianyin::sync_diagnostics", tracing::Level::DEBUG) {
            return Ok(sync.update(t1_endpoint_us, t2_zone_us, t3_zone_us, t4_endpoint_us));
        }
        // Sample under the existing owner lock, but format/write only after releasing it.
        let before = sync.health();
        let predicted_zone_us = sync.client_to_server_micros(t4_endpoint_us);
        let outcome = sync.update(t1_endpoint_us, t2_zone_us, t3_zone_us, t4_endpoint_us);
        let after = sync.health();
        let updated_zone_us = sync.client_to_server_micros(t4_endpoint_us);
        let observed_endpoint_us = sync.clock().now_micros();
        drop(sync);
        let observed_boottime_us = crate::music_player::sync::monotonic_clock::monotonic_usec();
        let (observed_monotonic_us, observed_raw_us) = diagnostic_os_clocks();
        tracing::debug!(
            target: "lianyin::sync_diagnostics",
            event = "sync_clock_probe",
            clock_id = self.diagnostic_id,
            clock_epoch = self.captured_epoch,
            t1_endpoint_us, t2_zone_us, t3_zone_us, t4_endpoint_us,
            observed_endpoint_us, observed_boottime_us,
            ?observed_monotonic_us, ?observed_raw_us,
            ?predicted_zone_us, ?updated_zone_us, ?outcome,
            before_stale = before.stale,
            before_age_us = ?before.sample_age_us,
            accepted_samples = after.accepted_samples,
            synchronized = after.synchronized,
            settled = after.settled,
            stale = after.stale,
            "canonical clock probe evidence"
        );
        Ok(outcome)
    }

    pub(crate) fn endpoint_to_zone_us(&self, endpoint_us: i64) -> Result<Option<i64>, ClockCapabilityError> {
        self.validate()?;
        let sync = self.sync.lock();
        self.validate()?;
        Ok(sync.client_to_server_micros(endpoint_us))
    }

    /// Probe timestamps on the peer use its Zone clock. Map them into this backend's
    /// Zone clock, accounting for the local renderer clock's platform-specific epoch.
    pub(crate) fn peer_interval_in_local_zone(&self, start: i64, end: i64) -> Option<(i64, i64)> {
        self.validate().ok()?;
        let sync = self.sync.lock();
        let health = sync.health();
        if !health.synchronized || !health.settled || health.stale {
            return None;
        }
        let local_offset =
            crate::music_player::sync::monotonic_clock::monotonic_usec().saturating_sub(sync.clock().now_micros());
        let first = sync.server_to_client_micros(start)?.saturating_add(local_offset);
        let last = sync.server_to_client_micros(end)?.saturating_add(local_offset);
        self.validate().ok()?;
        Some((first, last))
    }

    #[cfg(test)]
    pub(crate) fn zone_to_endpoint_us(&self, zone_us: i64) -> Result<Option<i64>, ClockCapabilityError> {
        self.validate()?;
        let sync = self.sync.lock();
        self.validate()?;
        Ok(sync.server_to_client_micros(zone_us))
    }

    pub(crate) fn health(&self) -> Result<ClockHealthSnapshot, ClockCapabilityError> {
        self.validate()?;
        let sync = self.sync.lock();
        self.validate()?;
        Ok(sync.health())
    }

    #[cfg(test)]
    pub(crate) fn shares_owner_with(&self, sync: &Arc<Mutex<ClockSync>>) -> bool {
        Arc::ptr_eq(&self.sync, sync)
    }

    pub(crate) fn clock_sync(&self) -> Result<Arc<Mutex<ClockSync>>, ClockCapabilityError> {
        self.validate()?;
        Ok(Arc::clone(&self.sync))
    }
}

// Off the audio thread. Read both Android/Linux domains to distinguish suspend
// and frequency changes from a wall-clock-only adjustment. Failure stays unknown.
pub(super) fn diagnostic_os_clocks() -> (Option<i64>, Option<i64>) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        fn read(clock: libc::clockid_t) -> Option<i64> {
            let mut value = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: value is a valid writable timespec for the duration of the call.
            if unsafe { libc::clock_gettime(clock, &mut value) } != 0 {
                return None;
            }
            i64::try_from(i128::from(value.tv_sec) * 1_000_000 + i128::from(value.tv_nsec) / 1_000).ok()
        }
        (read(libc::CLOCK_MONOTONIC), read(libc::CLOCK_MONOTONIC_RAW))
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        (None, None)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use sendspin::sync::{ClockStaleReason, ClockUpdateOutcome};

    use super::*;

    #[derive(Debug)]
    struct ManualEndpointClock {
        now_us: AtomicI64,
    }

    impl ManualEndpointClock {
        fn new(now_us: i64) -> Self {
            Self {
                now_us: AtomicI64::new(now_us),
            }
        }

        fn set(&self, now_us: i64) {
            self.now_us.store(now_us, Ordering::SeqCst);
        }
    }

    impl Clock for ManualEndpointClock {
        fn now_micros(&self) -> i64 {
            self.now_us.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn local_zone_clock_uses_the_producer_time_domain() {
        use crate::music_player::sync::monotonic_clock::monotonic_usec;

        let owner = CanonicalEndpointClock::new_local_zone_session();
        let before = monotonic_usec();
        let now = owner.capability().zone_now_us().unwrap().unwrap();
        let after = monotonic_usec();
        assert!(
            (before..=after).contains(&now),
            "local presentation time {now} must share the producer domain {before}..={after}"
        );
    }

    #[test]
    fn local_zone_clock_stays_ready_without_samples_and_reset_fences_old_handles() {
        let clock = Arc::new(ManualEndpointClock::new(253_000_000_000));
        let mut owner = CanonicalEndpointClock::with_clock(clock.clone(), true);
        let old = owner.capability();
        let old_renderer_clock = old.clock_sync().unwrap();
        for now in [253_000_000_000, 253_006_000_000, 339_400_000_000] {
            clock.set(now);
            assert_eq!(old.zone_now_us(), Ok(Some(now)));
            assert_eq!(old.zone_to_endpoint_us(now + 1_250_000), Ok(Some(now + 1_250_000)));
            let health = old.health().unwrap();
            assert!(health.synchronized && health.settled && !health.stale);
            assert_eq!(health.accepted_samples, 0);
        }
        let current = owner.reset_session();
        assert_eq!(old.zone_now_us(), Err(ClockCapabilityError::StaleSession));
        assert_eq!(current.zone_now_us(), Ok(Some(339_400_000_000)));
        assert!(!current.shares_owner_with(&old_renderer_clock));
        old_renderer_clock.lock().reset();
        assert!(current.health().unwrap().synchronized);
    }

    #[test]
    fn sync_gate0_integration_clock_owner_rejects_duplicate_t4_without_rewriting_filter() {
        let clock = Arc::new(ManualEndpointClock::new(1_000));
        let owner = CanonicalEndpointClock::new(clock.clone());
        let capability = owner.capability();
        let t1 = capability.begin_probe().unwrap();
        clock.set(1_100);
        assert_eq!(
            capability.complete_probe(t1, 6_000, 6_000),
            Ok(ClockUpdateOutcome::Applied)
        );

        clock.set(2_000);
        let t1 = capability.begin_probe().unwrap();
        clock.set(2_100);
        assert_eq!(
            capability.complete_probe(t1, 7_000, 7_000),
            Ok(ClockUpdateOutcome::Applied)
        );
        let before = capability.health().unwrap();
        let before_conversions = (
            [-10_000, 0, 3_000, 10_000].map(|point| capability.endpoint_to_zone_us(point)),
            [-10_000, 0, 3_000, 10_000].map(|point| capability.zone_to_endpoint_us(point)),
        );
        assert_eq!(
            capability.complete_probe(t1, 7_000, 7_000),
            Ok(ClockUpdateOutcome::RejectedNonMonotonicT4)
        );
        let after = capability.health().unwrap();
        let mut expected = before;
        expected.rejected_non_monotonic_t4 = 1;
        assert_eq!(after, expected, "only the typed rejection counter may change");
        assert_eq!(
            (
                [-10_000, 0, 3_000, 10_000].map(|point| capability.endpoint_to_zone_us(point)),
                [-10_000, 0, 3_000, 10_000].map(|point| capability.zone_to_endpoint_us(point)),
            ),
            before_conversions,
            "the wrapper must not mirror or mutate the canonical filter"
        );

        clock.set(3_000);
        let t1 = capability.begin_probe().unwrap();
        clock.set(3_100);
        assert_eq!(
            capability.complete_probe(t1, 8_000, 8_000),
            Ok(ClockUpdateOutcome::Applied)
        );
        assert_eq!(
            capability.health().unwrap().accepted_samples,
            before.accepted_samples + 1
        );
    }

    #[test]
    fn sync_gate0_integration_clock_owner_keeps_endpoint_and_zone_domains_distinct() {
        let clock = Arc::new(ManualEndpointClock::new(1_000));
        let owner = CanonicalEndpointClock::new(clock.clone());
        let capability = owner.capability();
        let t1 = capability.begin_probe().unwrap();
        clock.set(1_100);
        assert_eq!(
            capability.complete_probe(t1, 6_000, 6_000),
            Ok(ClockUpdateOutcome::Applied)
        );

        clock.set(2_000);
        let t1 = capability.begin_probe().unwrap();
        clock.set(2_100);
        assert_eq!(
            capability.complete_probe(t1, 7_000, 7_000),
            Ok(ClockUpdateOutcome::Applied)
        );

        assert_eq!(capability.endpoint_to_zone_us(3_000), Ok(Some(7_950)));
        assert_eq!(capability.zone_to_endpoint_us(7_950), Ok(Some(3_000)));
    }

    fn settle(capability: &EndpointClockCapability, clock: &Arc<ManualEndpointClock>, base: i64) {
        for index in 0..10_i64 {
            let t1 = base + index * 100_000;
            clock.set(t1);
            let captured = capability.begin_probe().unwrap();
            clock.set(t1 + 100);
            assert_eq!(
                capability.complete_probe(captured, t1 + 5_000, t1 + 5_000),
                Ok(ClockUpdateOutcome::Applied)
            );
        }
    }

    #[test]
    fn sync_gate0_integration_clock_owner_stopped_sampling_becomes_stale() {
        let clock = Arc::new(ManualEndpointClock::new(1_000_000));
        let owner = CanonicalEndpointClock::new(clock.clone());
        let capability = owner.capability();
        settle(&capability, &clock, 1_000_000);
        assert!(capability.health().unwrap().settled);

        clock.set(1_900_100 + 5_000_001);
        let health = capability.health().unwrap();
        assert!(health.stale);
        assert_eq!(health.stale_reason, Some(ClockStaleReason::SampleExpired));
        assert_eq!(capability.endpoint_to_zone_us(8_000_000), Ok(None));
    }

    #[test]
    fn endpoint_clock_session_reset_fences_old_capability_and_renderer() {
        let clock = Arc::new(ManualEndpointClock::new(1_000_000));
        let mut owner = CanonicalEndpointClock::new(clock.clone());
        let old_capability = owner.capability();
        let old_renderer_clock = owner.clock_sync();
        assert!(old_capability.shares_owner_with(&old_renderer_clock));

        settle_capability(&old_capability, &clock, 1_000_000);
        // After suspend the renderer clock can still see a fresh, settled
        // filter even though its mapping to the remote Zone is no longer valid.
        assert!(!old_capability.health().unwrap().stale);
        assert!(owner.suspend_gap_us().is_none());
        owner.local_delta_us -= 26_780_000;
        assert!(owner.suspend_gap_us().unwrap() > 26_000_000);
        assert!(owner.suspend_gap_us().is_none());

        let new_capability = owner.reset_session();
        assert!(!old_renderer_clock.lock().is_synchronized());
        assert_eq!(old_capability.health(), Err(ClockCapabilityError::StaleSession));
        assert_eq!(
            old_capability.update(10_000_000, 10_005_000, 10_005_000, 10_000_100),
            Err(ClockCapabilityError::StaleSession)
        );
        let new_renderer_clock = owner.clock_sync();
        assert!(
            !Arc::ptr_eq(&old_renderer_clock, &new_renderer_clock),
            "reset must replace the canonical renderer clock owner"
        );
        assert!(!new_capability.shares_owner_with(&old_renderer_clock));
        assert!(new_capability.shares_owner_with(&new_renderer_clock));
        settle_capability(&new_capability, &clock, 10_000_000);
        let health = new_capability.health().unwrap();
        assert!(health.synchronized);
        assert!(health.settled);
        assert!(!health.stale);

        old_renderer_clock.lock().reset();
        assert_eq!(
            new_capability.health().unwrap(),
            health,
            "an old renderer handle must not mutate the new session"
        );
    }

    fn settle_capability(capability: &EndpointClockCapability, clock: &Arc<ManualEndpointClock>, base: i64) {
        for index in 0..10_i64 {
            let t1 = base + index * 100_000;
            clock.set(t1);
            clock.set(t1 + 100);
            assert_eq!(
                capability.update(t1, t1 + 5_000, t1 + 5_000, t1 + 100),
                Ok(ClockUpdateOutcome::Applied)
            );
        }
    }
}
