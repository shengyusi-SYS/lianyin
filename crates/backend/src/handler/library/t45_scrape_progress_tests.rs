#![cfg(test)]

use crate::handler::scrape::{RootActivityErrorKind, RootScanActivityTracker, RootScanOrigin};
use lianyin_share::structs::library::{RootLibraryScrapeStatsSnapshot, RootScanPhase};

fn idle_snapshot() -> RootLibraryScrapeStatsSnapshot {
    RootLibraryScrapeStatsSnapshot {
        root_library_id: "root".into(),
        can_manual_scan: true,
        ..Default::default()
    }
}

// T0: explicit metadata requeue can happen while directory enumeration is active.
// Its progress must not erase the scan's remaining enumeration responsibility.
#[test]
fn cli_release_local_scan_requeue_cannot_complete_active_enumeration() {
    let tracker = RootScanActivityTracker::default();
    let id = tracker.begin_cycle("root", RootScanOrigin::AcceptedScan);
    assert_eq!(tracker.begin_cycle("root", RootScanOrigin::LocalRequeue), id);
    tracker.mark_progressed("root");
    assert_eq!(
        tracker.settle(tracker.token("root").as_ref(), &idle_snapshot()),
        Some(false),
        "enumeration has not finished"
    );
    tracker.finish_scan("root", &id, false, None);
    assert_eq!(
        tracker.settle(tracker.token("root").as_ref(), &idle_snapshot()),
        Some(true)
    );
}

#[test]
fn cli_release_local_scan_retains_settled_result_until_replaced_or_removed() {
    let tracker = RootScanActivityTracker::default();
    let id = tracker.begin_cycle("root", RootScanOrigin::AcceptedScan);
    tracker.finish_scan("root", &id, false, None);
    let final_stats = RootLibraryScrapeStatsSnapshot {
        total_count: 8,
        direct_count: 3,
        completed_count: 6,
        failed_count: 2,
        ..idle_snapshot()
    };
    assert_eq!(tracker.settle(tracker.token("root").as_ref(), &final_stats), Some(true));
    tracker.mark_progressed("root"); // a late worker cannot reopen this result
    assert_eq!(
        tracker.settle(tracker.token("root").as_ref(), &idle_snapshot()),
        Some(false)
    );
    let retained = tracker.snapshot("root").unwrap();
    assert_eq!(retained.activity_id, id);
    assert_eq!(retained.phase, RootScanPhase::Finished);
    assert_eq!(retained.result, Some(final_stats));
    assert_ne!(tracker.begin_cycle("root", RootScanOrigin::LocalRequeue), id);
    tracker.forget("root");
    assert!(tracker.snapshot("root").is_none());
}

#[test]
fn cli_release_local_scan_stale_handoffs_cannot_settle_new_work() {
    let tracker = RootScanActivityTracker::default();
    let old = tracker.begin_cycle("root", RootScanOrigin::AcceptedScan);
    tracker.finish_scan("root", &old, false, None);
    let old_sample = tracker.token("root");
    let current = tracker.begin_cycle("root", RootScanOrigin::AcceptedScan);
    tracker.finish_scan("root", &old, false, Some("late old failure".into()));
    assert_eq!(tracker.settle(old_sample.as_ref(), &idle_snapshot()), None);
    let view = tracker.snapshot("root").unwrap();
    assert_eq!(view.activity_id, current);
    assert_eq!(view.phase, RootScanPhase::Enumerating);
    assert_eq!(view.scan_failure, None);
    tracker.finish_scan("root", &current, false, None);
    let before_requeue = tracker.token("root");
    tracker.begin_cycle("root", RootScanOrigin::LocalRequeue);
    assert_eq!(tracker.settle(before_requeue.as_ref(), &idle_snapshot()), None);
    assert_eq!(
        tracker.settle(
            tracker.token("root").as_ref(),
            &RootLibraryScrapeStatsSnapshot {
                is_busy: true,
                can_manual_scan: false,
                ..idle_snapshot()
            }
        ),
        Some(false)
    );
    assert_eq!(
        tracker.settle(tracker.token("root").as_ref(), &idle_snapshot()),
        Some(true)
    );
}

#[test]
fn t45_scrape_progress_recovery_requires_real_progress() {
    let tracker = RootScanActivityTracker::default();
    tracker.begin_cycle("root", RootScanOrigin::RecoveryResume);
    assert_eq!(
        tracker.settle(tracker.token("root").as_ref(), &idle_snapshot()),
        Some(false)
    );
    tracker.mark_progressed("root");
    assert_eq!(
        tracker.settle(tracker.token("root").as_ref(), &idle_snapshot()),
        Some(true)
    );
    assert_eq!(tracker.snapshot("root").unwrap().origin, RootScanOrigin::RecoveryResume);
}

#[test]
fn t45_scrape_progress_warning_dedupes_per_root_and_error_kind() {
    let tracker = RootScanActivityTracker::default();
    assert!(tracker.should_emit_warning("root-a", RootActivityErrorKind::RootStatsSnapshotFailed));
    assert!(!tracker.should_emit_warning("root-a", RootActivityErrorKind::RootStatsSnapshotFailed));
    assert!(tracker.should_emit_warning("root-a", RootActivityErrorKind::RootProgressPipelineFailed));
    assert!(tracker.should_emit_warning("root-b", RootActivityErrorKind::RootStatsSnapshotFailed));
}

#[test]
fn cli_release_local_scan_stop_is_scoped_to_the_requested_activity() {
    use lianyin_share::structs::library::{RootScanStopRejection, RootScanStopReturn};
    let tracker = RootScanActivityTracker::default();
    let first = tracker.begin_cycle("root", RootScanOrigin::AcceptedScan);
    let first_token = tracker.enumeration_cancellation("root", &first).unwrap();
    let other = tracker.begin_cycle("other", RootScanOrigin::AcceptedScan);
    let other_token = tracker.enumeration_cancellation("other", &other).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            tracker.stop_enumeration("root", &first),
            RootScanStopReturn::Stopping(_)
        ));
    }
    assert!(first_token.is_cancelled());
    assert!(!other_token.is_cancelled());
    assert_eq!(
        tracker.settle(tracker.token("root").as_ref(), &idle_snapshot()),
        Some(false)
    );
    tracker.finish_scan("root", &first, true, None);
    assert!(matches!(
        tracker.stop_enumeration("root", &first),
        RootScanStopReturn::EnumerationFinished(_)
    ));
    assert_eq!(
        tracker.settle(tracker.token("root").as_ref(), &idle_snapshot()),
        Some(true)
    );
    let result = tracker.snapshot("root").unwrap();
    assert!(result.scan_stopped);
    assert!(result.scan_failure.is_none());
    let next = tracker.begin_cycle("root", RootScanOrigin::AcceptedScan);
    assert_eq!(
        tracker.stop_enumeration("root", &first),
        RootScanStopReturn::Rejected(RootScanStopRejection::ActivityChanged)
    );
    assert!(!tracker.enumeration_cancellation("root", &next).unwrap().is_cancelled());
}
