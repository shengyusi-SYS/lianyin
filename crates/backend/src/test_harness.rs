//! Test harness for lifecycle and integration tests.
//!
//! Provides a [`TestHarness`] that creates an isolated temporary directory
//! suitable for unit and integration tests.  Call [`new_storage_owner`] to
//! create a [`StorageOwner`] pointing into the temp directory.
//!
//! Does **not** touch the process‑global [`crate::db::APP_DB`].

use std::path::PathBuf;

use anyhow::Result;

use crate::lifecycle::storage::StorageOwner;

/// Existing local-authority fixtures use the isolated host identity when one
/// is installed. Pure projection fixtures need no store or runtime.
pub(crate) fn zone_target(zone_id: impl Into<String>) -> lianyin_share::structs::zone_control::ZoneTarget {
    let installed = crate::db::APP_DB.lock().unwrap().clone();
    let host_endpoint_id = installed
        .map(|db| db.get_auth_identity().unwrap().public_key)
        .unwrap_or_else(|| {
            "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                .parse()
                .unwrap()
        });
    lianyin_share::structs::zone_control::ZoneTarget {
        zone_id: zone_id.into(),
        host_endpoint_id,
    }
}

/// Capture the seeded local authority as a real caller would, without reading
/// player/audio state. Callers own their isolated DB and authority setup.
pub(crate) fn current_playback_guard(db: &crate::db::AppDb) -> lianyin_share::structs::invoke::PlaybackAuthorityGuard {
    use lianyin_share::structs::{
        invoke::PlaybackAuthorityGuard,
        player_state::{AuthorityLifecyclePhase, ZoneControlAuthorityState},
    };
    let snapshot = db
        .get_committed_authority_bundle()
        .unwrap()
        .expect("fixture seeded committed authority")
        .snapshot;
    let target = snapshot.authority.target().expect("fixture selected a Zone").clone();
    assert_eq!(snapshot.local_endpoint_id, Some(target.host_endpoint_id));
    PlaybackAuthorityGuard {
        target,
        control_authority_revision: snapshot.control_authority_revision,
        remote: None,
        authority_phase: if matches!(snapshot.authority, ZoneControlAuthorityState::Active { .. }) {
            AuthorityLifecyclePhase::Active
        } else {
            AuthorityLifecyclePhase::Frozen
        },
    }
}

/// Isolated test environment with a temp directory.
///
/// Dropping the harness removes the temp directory (best-effort).
pub struct TestHarness {
    /// Temporary directory that owns all test data.
    pub temp_dir: tempfile::TempDir,
}

impl TestHarness {
    /// Create a new test harness with an isolated temp directory.
    pub fn new() -> Result<Self> {
        let temp_dir =
            tempfile::tempdir().map_err(|e| anyhow::anyhow!("Failed to create temp dir for test harness: {e}"))?;

        Ok(Self { temp_dir })
    }

    /// Create a new [`StorageOwner`] scoped to the harness's temp directory.
    ///
    /// Each call creates a fresh storage layer (new JSON + SQLite stores).
    /// Tests that need to read data written by a previous call should
    /// reuse the same [`StorageOwner`] or clone the [`crate::db::AppDb`].
    pub fn new_storage_owner(&self) -> Result<StorageOwner> {
        StorageOwner::new_for_test(self.temp_dir.path().to_path_buf())
    }

    /// Return the path to the temp directory.
    pub fn data_dir(&self) -> PathBuf {
        self.temp_dir.path().to_path_buf()
    }
}

/// Local fixtures must explicitly opt out of peer setup. A network-dependent
/// fixture accidentally enabled in this build must fail before testing offline.
pub(crate) async fn handler_endpoint(
    db: &crate::db::AppDb,
    with_endpoint: bool,
) -> Option<std::sync::Arc<crate::endpoint_server::EndpointServer>> {
    if !with_endpoint {
        return None;
    }
    #[cfg(not(feature = "local-preview"))]
    {
        Some(
            crate::endpoint_server::EndpointServer::build_for_tests(db.get_auth_identity().unwrap().secret_key())
                .await
                .unwrap(),
        )
    }
    #[cfg(feature = "local-preview")]
    {
        let _ = db;
        panic!("a peer test needs the full build")
    }
}
