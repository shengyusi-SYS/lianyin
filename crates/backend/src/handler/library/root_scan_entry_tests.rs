#![cfg(test)]

use std::collections::HashSet;

use lianyin_share::structs::{
    external_source::ExternalSourceKind,
    invoke::{LibraryScanSubmission, RescanAllLibrariesInvoke},
    library::{Library, RootLibraryScrapeStatsSnapshot},
};

use super::{build_local_root_scan_snapshot, partition_root_scan_targets};

#[tokio::test]
async fn root_scan_entry_rescan_all_starts_only_scannable_roots() {
    let context = super::remove_library_tests::Context::new("scan-all-sources").await;
    let folder = tempfile::tempdir().unwrap();
    let local = Library::new("file-root".into(), folder.path()).unwrap();
    context.handler.db.create_library(&local).unwrap();
    let mut catalog = Library::empty("catalog-root".into());
    catalog.meta.name = "Catalog only".into();
    catalog.meta.path = "remote://fixture/catalog".into();
    context.handler.db.create_library(&catalog).unwrap();
    let external = crate::external_source::tests::ProtocolFixture::new(ExternalSourceKind::WebDav).await;
    external.admit(&context.handler.db, "dav-root").await;

    let result = context
        .handler
        .rescan_all_libraries(RescanAllLibrariesInvoke)
        .await
        .unwrap();
    assert_eq!(
        result.accepted_root_ids.into_iter().collect::<HashSet<_>>(),
        HashSet::from([local.meta.id, "dav-root".into()])
    );
    assert!(result.skipped_busy_root_ids.is_empty());
    assert!(
        result
            .submissions
            .iter()
            .any(|submission| submission.library_id == "file-root"
                && matches!(submission.scan, LibraryScanSubmission::Local { .. }))
    );
    assert!(
        result
            .submissions
            .iter()
            .any(|submission| submission.library_id == "dav-root"
                && matches!(submission.scan, LibraryScanSubmission::CatalogUpdate { .. }))
    );
    assert!(
        !context
            .handler
            .get_local_root_library_scan_snapshots()
            .await
            .unwrap()
            .into_iter()
            .find(|snapshot| snapshot.root_library_id == catalog.meta.id)
            .unwrap()
            .can_manual_scan
    );
    context.handler.scrape_scheduler.drain_root_scans().await;
    context.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
    context.cleanup().await;
}

#[test]
fn root_scan_entry_rescan_all_skips_roots_busy_in_phase1_or_phase2() {
    let result = partition_root_scan_targets(
        ["phase1-busy".to_string(), "phase2-busy".to_string(), "idle".to_string()],
        HashSet::from(["phase1-busy".to_string(), "phase2-busy".to_string()]),
    );

    assert_eq!(result.accepted_root_ids, vec!["idle".to_string()]);
    assert_eq!(
        result.skipped_busy_root_ids,
        vec!["phase1-busy".to_string(), "phase2-busy".to_string()]
    );
}

#[test]
fn root_scan_entry_get_local_root_stats_returns_initial_snapshots_and_busy_flags() {
    let snapshot = build_local_root_scan_snapshot("root".to_string(), 8, 3, 4, 1, true);

    assert_eq!(
        snapshot,
        RootLibraryScrapeStatsSnapshot {
            root_library_id: "root".to_string(),
            total_count: 8,
            direct_count: 3,
            completed_count: 4,
            failed_count: 1,
            is_busy: true,
            can_manual_scan: false,
        }
    );
}
