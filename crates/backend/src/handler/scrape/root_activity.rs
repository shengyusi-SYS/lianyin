//! Per-root activity receipts, owned by the original scraper. This tracks
//! observation and settlement; DB claims still own all actual metadata work.
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
};

use lianyin_share::structs::library::{
    RootLibraryScrapeStatsSnapshot, RootScanActivity, RootScanOrigin, RootScanPhase, RootScanStopRejection,
    RootScanStopReturn,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RootActivityErrorKind {
    Phase1RootScanFailed,
    LocalRequeueFailed,
    RootStatsSnapshotFailed,
    RootProgressPipelineFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActivityToken {
    activity_id: String,
    revision: u64,
}

struct RootScanActivityCycle {
    view: RootScanActivity,
    lifetime: CancellationToken,
    enumeration_cancel: CancellationToken,
    revision: u64,
    progressed_after_recovery: bool,
    warned_error_kinds: BTreeSet<RootActivityErrorKind>,
}

impl RootScanActivityCycle {
    fn new(origin: RootScanOrigin) -> Self {
        let lifetime = CancellationToken::new();
        Self {
            view: RootScanActivity {
                activity_id: Uuid::now_v7().to_string(),
                origin,
                phase: if origin == RootScanOrigin::AcceptedScan {
                    RootScanPhase::Enumerating
                } else {
                    RootScanPhase::Scraping
                },
                scan_failure: None,
                scan_stopped: false,
                result: None,
            },
            revision: 0,
            enumeration_cancel: lifetime.child_token(),
            lifetime,
            progressed_after_recovery: false,
            warned_error_kinds: BTreeSet::new(),
        }
    }

    fn token(&self) -> ActivityToken {
        ActivityToken {
            activity_id: self.view.activity_id.clone(),
            revision: self.revision,
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct RootScanActivityTracker {
    cycles: Arc<Mutex<HashMap<String, RootScanActivityCycle>>>,
}

impl RootScanActivityTracker {
    pub(crate) fn reserve_local_recheck(
        &self,
        root: &str,
        reserve: impl FnOnce() -> anyhow::Result<bool>,
    ) -> anyhow::Result<(bool, Option<String>)> {
        let mut cycles = self.cycles.lock().expect("root scan activity tracker poisoned");
        if !reserve()? {
            return Ok((false, None));
        }
        let activity = cycles
            .get_mut(root)
            .filter(|cycle| cycle.view.phase == RootScanPhase::Scraping)
            .map(|cycle| {
                // The DB reservation and token invalidation must precede any
                // settlement from an earlier idle snapshot.
                cycle.revision += 1;
                cycle.enumeration_cancel = cycle.lifetime.child_token();
                cycle.view.activity_id.clone()
            });
        Ok((true, activity))
    }

    pub(crate) fn begin_cycle(&self, root: &str, origin: RootScanOrigin) -> String {
        let mut cycles = self.cycles.lock().expect("root scan activity tracker poisoned");
        if origin == RootScanOrigin::LocalRequeue {
            if let Some(cycle) = cycles
                .get_mut(root)
                .filter(|cycle| cycle.view.phase != RootScanPhase::Finished)
            {
                // Extra work joins this active root. Invalidate statistics sampled
                // before this handoff without replacing an accepted scan receipt.
                cycle.revision += 1;
                return cycle.view.activity_id.clone();
            }
        }
        let cycle = RootScanActivityCycle::new(origin);
        let id = cycle.view.activity_id.clone();
        if let Some(previous) = cycles.insert(root.to_owned(), cycle) {
            previous.lifetime.cancel();
        }
        id
    }

    pub(crate) fn bootstrap_recovery_cycles(&self, roots: impl IntoIterator<Item = String>) {
        for root in roots {
            self.begin_cycle(&root, RootScanOrigin::RecoveryResume);
        }
    }

    pub(crate) fn enumeration_cancellation(&self, root: &str, activity_id: &str) -> Option<CancellationToken> {
        self.cycles
            .lock()
            .expect("root scan activity tracker poisoned")
            .get(root)
            .filter(|cycle| cycle.view.activity_id == activity_id)
            .map(|cycle| cycle.enumeration_cancel.clone())
    }

    pub(crate) fn stop_enumeration(&self, root: &str, activity_id: &str) -> RootScanStopReturn {
        let mut cycles = self.cycles.lock().expect("root scan activity tracker poisoned");
        let Some(cycle) = cycles.get_mut(root) else {
            return RootScanStopReturn::Rejected(RootScanStopRejection::ActivityNotFound);
        };
        if cycle.view.activity_id != activity_id {
            return RootScanStopReturn::Rejected(RootScanStopRejection::ActivityChanged);
        }
        match cycle.view.phase {
            RootScanPhase::Enumerating => {
                cycle.view.phase = RootScanPhase::Stopping;
                cycle.revision += 1;
                cycle.enumeration_cancel.cancel();
                RootScanStopReturn::Stopping(cycle.view.clone())
            }
            RootScanPhase::Stopping => RootScanStopReturn::Stopping(cycle.view.clone()),
            RootScanPhase::Scraping | RootScanPhase::Finished => {
                RootScanStopReturn::EnumerationFinished(cycle.view.clone())
            }
        }
    }

    pub(crate) fn finish_scan(&self, root: &str, activity_id: &str, stopped: bool, failure: Option<String>) {
        let mut cycles = self.cycles.lock().expect("root scan activity tracker poisoned");
        if let Some(cycle) = cycles.get_mut(root).filter(|cycle| {
            cycle.view.activity_id == activity_id
                && matches!(cycle.view.phase, RootScanPhase::Enumerating | RootScanPhase::Stopping)
        }) {
            cycle.view.scan_failure = failure;
            cycle.view.scan_stopped = stopped;
            cycle.view.phase = RootScanPhase::Scraping;
            cycle.revision += 1;
        }
    }

    pub(crate) fn mark_progressed(&self, root: &str) {
        let mut cycles = self.cycles.lock().expect("root scan activity tracker poisoned");
        let cycle = cycles
            .entry(root.to_owned())
            .or_insert_with(|| RootScanActivityCycle::new(RootScanOrigin::RecoveryResume));
        // A late worker notification must not reopen or rewrite a settled result.
        if cycle.view.phase != RootScanPhase::Finished && !cycle.progressed_after_recovery {
            cycle.progressed_after_recovery = true;
            cycle.revision += 1;
        }
    }

    pub(crate) fn should_emit_warning(&self, root: &str, error: RootActivityErrorKind) -> bool {
        let mut cycles = self.cycles.lock().expect("root scan activity tracker poisoned");
        cycles
            .entry(root.to_owned())
            .or_insert_with(|| RootScanActivityCycle::new(RootScanOrigin::RecoveryResume))
            .warned_error_kinds
            .insert(error)
    }

    pub(crate) fn token(&self, root: &str) -> Option<ActivityToken> {
        self.cycles
            .lock()
            .expect("root scan activity tracker poisoned")
            .get(root)
            .map(|cycle| cycle.token())
    }

    /// Settle against the root snapshot read for this token. A requeue arriving
    /// after settlement starts a new activity; this receipt does not promise the
    /// root stays idle. New identities/requeue handoffs invalidate stale reads.
    pub(crate) fn settle(
        &self,
        token: Option<&ActivityToken>,
        snapshot: &RootLibraryScrapeStatsSnapshot,
    ) -> Option<bool> {
        let mut cycles = self.cycles.lock().expect("root scan activity tracker poisoned");
        let Some(cycle) = cycles.get_mut(&snapshot.root_library_id) else {
            return token.is_none().then_some(false);
        };
        if token != Some(&cycle.token()) {
            return None;
        }
        if snapshot.is_busy
            || cycle.view.phase != RootScanPhase::Scraping
            || (cycle.view.origin == RootScanOrigin::RecoveryResume && !cycle.progressed_after_recovery)
        {
            return Some(false);
        }
        cycle.view.phase = RootScanPhase::Finished;
        cycle.view.result = Some(snapshot.clone());
        cycle.revision += 1;
        Some(true)
    }

    pub(crate) fn snapshot(&self, root: &str) -> Option<RootScanActivity> {
        self.cycles
            .lock()
            .expect("root scan activity tracker poisoned")
            .get(root)
            .map(|cycle| cycle.view.clone())
    }

    pub(crate) fn forget(&self, root: &str) {
        let cycle = self
            .cycles
            .lock()
            .expect("root scan activity tracker poisoned")
            .remove(root);
        if let Some(cycle) = cycle {
            cycle.lifetime.cancel();
        }
    }
}
