//! T2: fixed real SQLite/transport handoffs protect unrelated user operations.
//! The existing acquired trace pauses real DB ownership, without fabricated results.
//! Nextest isolates the subscriber in each test process.
use crate::{
    db::AppDb,
    favorite_sync::{catalog_update::CatalogOperationSource, runtime::FavoriteSyncRuntime},
};
use lianyin_share::structs::{
    catalog_metadata::{CatalogUpdateFailure, CatalogUpdatePhase, CatalogUpdateTarget},
    settings::CatalogUpdatePolicy,
    sharing::ContentSource,
};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

struct ReleaseSql(Option<mpsc::Sender<()>>);
impl Drop for ReleaseSql {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}
fn pause_next_sql(operation: &'static str) -> (tokio::sync::oneshot::Receiver<()>, ReleaseSql) {
    use tracing::{
        Event, Subscriber,
        field::{Field, Visit},
    };
    use tracing_subscriber::{Layer, layer::Context, prelude::*};
    struct Pause {
        operation: &'static str,
        gate: std::sync::Mutex<Option<(tokio::sync::oneshot::Sender<()>, mpsc::Receiver<()>)>>,
    }
    #[derive(Default)]
    struct Acquired {
        message: bool,
        operation: String,
    }
    impl Visit for Acquired {
        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "operation" {
                self.operation = value.into();
            }
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.message = format!("{value:?}") == "catalog database query acquired";
            }
        }
    }
    impl<S: Subscriber> Layer<S> for Pause {
        fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
            let mut acquired = Acquired::default();
            event.record(&mut acquired);
            if acquired.message && acquired.operation == self.operation {
                let paused = self.gate.lock().unwrap().take();
                if let Some((entered, released)) = paused {
                    let _ = entered.send(());
                    let _ = released.recv();
                }
            }
        }
    }
    let (entered, rx) = tokio::sync::oneshot::channel();
    let (release, released) = mpsc::channel();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Pause {
        operation,
        gate: std::sync::Mutex::new(Some((entered, released))),
    }))
    .unwrap();
    (rx, ReleaseSql(Some(release)))
}
fn begin(runtime: &FavoriteSyncRuntime, id: &str) -> Arc<crate::favorite_sync::catalog_update::CatalogOperation> {
    runtime
        .begin_catalog_operation(
            CatalogUpdateTarget::Library(id.into()),
            id.into(),
            CatalogOperationSource::Peer(ContentSource {
                origin_endpoint_id: "peer".into(),
                origin_id: "remote".into(),
                ..Default::default()
            }),
            "request".into(),
            false,
            CatalogUpdatePolicy::Ask,
            None,
        )
        .unwrap()
        .0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_settlement_allows_other_target_view_stop_and_registration() {
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let runtime = Arc::new(FavoriteSyncRuntime::default());
    let a = begin(&runtime, "a");
    let b = begin(&runtime, "b");
    let mut library = lianyin_share::structs::library::Library::empty("a".into());
    library.private.source = Some(a.source.peer().unwrap().clone());
    db.create_library(&library).unwrap();
    let (entered, release) = pause_next_sql("update_catalog_source");
    let worker = tokio::task::spawn_blocking({
        let runtime = runtime.clone();
        let db = db.clone();
        move || runtime.settle_catalog_operation(&a, &db, Some(CatalogUpdateFailure::SourceUnavailable))
    });
    let entered = tokio::time::timeout(Duration::from_secs(3), entered).await;
    if !matches!(entered, Ok(Ok(()))) {
        drop(release);
        tokio::time::timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        panic!("settlement did not reach its DB boundary: {entered:?}");
    }
    let mut unrelated = tokio::task::spawn_blocking({
        let runtime = runtime.clone();
        move || {
            assert_eq!(
                runtime
                    .latest_catalog_view(&CatalogUpdateTarget::Library("b".into()))
                    .unwrap()
                    .unwrap()
                    .phase,
                CatalogUpdatePhase::Fetching
            );
            let stopped = runtime
                .stop_catalog_operation(&b.view().unwrap().operation_id)
                .unwrap()
                .unwrap();
            assert_eq!(stopped.phase, CatalogUpdatePhase::Aborted);
            assert_eq!(begin(&runtime, "c").view().unwrap().phase, CatalogUpdatePhase::Fetching);
        }
    });
    let result = tokio::time::timeout(Duration::from_secs(3), &mut unrelated).await;
    drop(release);
    tokio::time::timeout(Duration::from_secs(3), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    if result.is_err() {
        tokio::time::timeout(Duration::from_secs(3), unrelated)
            .await
            .unwrap()
            .unwrap();
    }
    result.expect("unrelated target waited for A's DB settlement").unwrap();
}

#[cfg(not(feature = "local-preview"))]
include!("private_tests/contention_tests.rs");
