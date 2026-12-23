use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use tracing::info;

use crate::db::json_store::JsonStore;
use crate::db::sqlite_store::SqliteStore;
use crate::db::{self, AppDb};
use crate::lifecycle::instance::InstanceOwnerToken;

/// Owns the active profile's storage layer.
///
/// `StorageOwner` is the **only** constructor that opens JSON stores and SQLite
/// for the active profile.  It calls [`AppDb::converge_existing_permissions`]
/// on open to tighten file permissions, and sets the process‑global
/// [`db::APP_DB`] `Mutex<Option<AppDb>>` exactly once.
///
/// In tests, use [`StorageOwner::new_for_test`] which does **not** touch the
/// global `APP_DB`, ensuring parallel test isolation.  Tests that need the
/// global (e.g. actor integration tests) should set it manually via
/// `*db::APP_DB.lock().unwrap() = Some(db.clone())`.
pub struct StorageOwner {
    #[allow(dead_code)]
    data_dir: PathBuf,
    app_db: AppDb,
    commercial_authorization: Arc<crate::commercial_authorization::manager::CommercialAuthorizationManager>,
}

impl StorageOwner {
    /// Open storage for the default profile.
    ///
    /// The `owner` token proves that this process holds the singleton instance
    /// lock (see [`InstanceCoordinator`](super::instance::InstanceCoordinator)).
    ///
    /// This method:
    /// 1. Resolves the data directory via [`lianyin_share::data_dir`].
    /// 2. Opens JSON stores and SQLite.
    /// 3. Recovers an interrupted factory reset, if present.
    /// 4. Calls [`AppDb::converge_existing_permissions`] to tighten file
    ///    permissions.
    /// 5. Sets the process‑global [`db::APP_DB`].
    pub fn open_default(_owner: &InstanceOwnerToken) -> Result<Self> {
        let data_dir = lianyin_share::data_dir();
        Self::open_at(data_dir, true, AppDb::converge_existing_permissions)
    }

    fn open_at<F>(data_dir: PathBuf, install_global: bool, converge_permissions: F) -> Result<Self>
    where
        F: FnOnce(&AppDb) -> Result<Option<ErrorKind>>,
    {
        let config_dir = data_dir.join("config");
        let db_path = data_dir.join("lianyin.db");

        let json = JsonStore::new(config_dir)?;
        let identity = json.get_auth_identity()?;

        let sqlite = SqliteStore::new(&db_path, identity.public_key)?;

        let mut app_db = AppDb::from_parts(json, sqlite);
        // Recovery may have erased the old identity. Rebind before using it for
        // local content ownership, the self peer or commercial authorization.
        let identity = if app_db.recover_factory_reset_if_needed()? {
            app_db.reload_profile_identity()?
        } else {
            identity
        };
        #[cfg(target_os = "ios")]
        app_db.relocate_ios_managed_paths(
            &crate::platform::ios_container_paths::ManagedContainerPaths::for_profile(&data_dir)?,
        )?;
        app_db.initialize_external_library_trees()?;
        app_db.initialize_zone_workspaces()?;
        app_db.init_self_peer(&identity)?;
        if let Err(error) = app_db.clean_direct_addresses(chrono::Utc::now().timestamp().max(0) as u64, &[]) {
            tracing::warn!(?error, "Failed to clean expired direct addresses at startup");
        }
        db::init_favorites(&app_db)?;

        // Tighten core permissions strictly. A commercial-only failure is
        // passed to the commercial manager so it can fail closed in isolation.
        #[cfg(feature = "local-preview")]
        let commercial_authorization = {
            converge_permissions(&app_db)?;
            Arc::new(crate::commercial_authorization::manager::CommercialAuthorizationManager)
        };
        #[cfg(not(feature = "local-preview"))]
        let commercial_permission_failure_kind = converge_permissions(&app_db)?;

        #[cfg(not(feature = "local-preview"))]
        let commercial_authorization = Arc::new(
            crate::commercial_authorization::manager::CommercialAuthorizationManager::for_runtime_with_local_state_failure(
                app_db.clone(),
                identity.secret_key(),
                commercial_permission_failure_kind,
            )?,
        );

        // Set the global – must succeed exactly once in the production path.
        if install_global {
            let mut guard = db::APP_DB.lock().expect("APP_DB Mutex poisoned");
            if guard.is_some() {
                panic!("APP_DB already set – StorageOwner must be constructed exactly once");
            }
            *guard = Some(app_db.clone());
        }

        info!("AppDb initialized (JSON + SQLite)");

        Ok(Self {
            data_dir,
            app_db,
            commercial_authorization,
        })
    }

    /// Create a `StorageOwner` for testing in an isolated directory.
    ///
    /// Does **not** touch the process‑global [`db::APP_DB`].
    /// Tests should use `storage_owner.app_db()` to obtain an [`AppDb`]
    /// reference scoped to the test's temporary directory.
    pub fn new_for_test(data_dir: PathBuf) -> Result<Self> {
        // Deliberately skip permission convergence and global installation for
        // ordinary isolated tests. Production-shaped tests call `open_at`.
        Self::open_at(data_dir, false, |_| Ok(None))
    }

    /// Borrow the inner [`AppDb`].
    pub fn app_db(&self) -> &AppDb {
        &self.app_db
    }

    /// GUI and headless hosts use the same entry decision. Direct startup in
    /// local preview leaves the full build's setup and consent record untouched.
    pub fn requires_setup(&self) -> Result<bool> {
        Ok(!cfg!(feature = "local-preview") && !self.app_db.get_setup_state()?.is_completed())
    }

    pub fn commercial_authorization(
        &self,
    ) -> Arc<crate::commercial_authorization::manager::CommercialAuthorizationManager> {
        self.commercial_authorization.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(not(feature = "local-preview"))]
    use std::io::ErrorKind;

    use lianyin_share::structs::commercial_authorization::CommercialAccessView;

    use super::StorageOwner;
    #[cfg(not(feature = "local-preview"))]
    use crate::commercial_authorization::manager::CommercialManagerError;

    #[test]
    fn choosing_startup_path_does_not_complete_setup_or_accept_terms() {
        let temp = tempfile::tempdir().unwrap();
        let storage = StorageOwner::new_for_test(temp.path().to_owned()).unwrap();
        assert_eq!(storage.requires_setup().unwrap(), !cfg!(feature = "local-preview"));
        if cfg!(feature = "local-preview") {
            assert!(!temp.path().join("config/setup_state.json").exists());
        }
        let state = storage.app_db().get_setup_state().unwrap();
        assert!(!state.is_completed());
        assert!(state.license_acceptance.is_none());
    }

    #[cfg(feature = "local-preview")]
    #[test]
    fn local_preview_skips_unreadable_full_build_setup_record() {
        let temp = tempfile::tempdir().unwrap();
        let storage = StorageOwner::new_for_test(temp.path().to_owned()).unwrap();
        let path = temp.path().join("config/setup_state.json");
        let original = b"{unreadable-full-build-state";
        fs::write(&path, original).unwrap();
        assert!(!storage.requires_setup().unwrap());
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[cfg(feature = "local-preview")]
    #[test]
    fn preview_leaves_saved_commercial_state_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        fs::create_dir_all(&config).unwrap();
        let path = config.join("commercial_authorization.json");
        // Full builds recover malformed JSON. Preview startup must leave it alone.
        let original = b"{unreadable-full-build-state";
        fs::write(&path, original).unwrap();
        let storage = StorageOwner::new_for_test(temp.path().to_owned()).unwrap();
        let manager = storage.commercial_authorization();
        assert_eq!(manager.display_projection().access, CommercialAccessView::LocalOnly);
        assert!(!manager.display_projection().has_local_account_scope);
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[cfg(not(feature = "local-preview"))]
    #[tokio::test]
    async fn new_for_test_isolates_commercial_state_io_errors_from_free_local_startup() {
        let temp = tempfile::tempdir().expect("tempdir");
        let commercial_path = temp.path().join("config").join("commercial_authorization.json");
        fs::create_dir_all(&commercial_path).expect("directory-shaped I/O failure fixture");

        let storage =
            StorageOwner::new_for_test(temp.path().to_path_buf()).expect("free local storage must remain available");
        let commercial = storage.commercial_authorization();
        assert_eq!(commercial.display_projection().access, CommercialAccessView::LocalOnly);
        let Err(CommercialManagerError::LocalStateUnavailable { kind }) = commercial.logout().await else {
            panic!("commercial operation must preserve the startup I/O failure classification");
        };
        assert_ne!(kind, ErrorKind::Other);
    }

    #[cfg(not(feature = "local-preview"))]
    #[tokio::test]
    async fn production_shaped_open_isolates_commercial_permission_convergence_failure() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config_dir = temp.path().join("config");
        fs::create_dir_all(&config_dir).expect("config dir");
        fs::write(config_dir.join("commercial_authorization.json"), b"{not-json")
            .expect("malformed commercial fixture");

        let storage = StorageOwner::open_at(temp.path().to_path_buf(), false, |_| {
            Ok(Some(ErrorKind::PermissionDenied))
        })
        .expect("free local storage must survive a commercial-only permission failure");
        let commercial = storage.commercial_authorization();
        assert_eq!(commercial.display_projection().access, CommercialAccessView::LocalOnly);
        assert!(matches!(
            commercial.logout().await,
            Err(CommercialManagerError::LocalStateUnavailable {
                kind: ErrorKind::PermissionDenied
            })
        ));
    }
}
