//! The host holds one profile lock across storage startup, normal operation and drain.
//! Subsequent desktop processes contact that owner before opening any storage themselves.

use lianyin_share::{frontend_wake::ForegroundActivation, structs::lifecycle::BlockingStartupError};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use super::control_socket::{self, ContactError, ControlSocketListener};
#[cfg(not(target_os = "android"))]
use super::platform_paths;
use super::startup_error;

/// A storage opener must borrow the actual lock. Android isolates the app per package.
#[derive(Debug)]
pub struct InstanceOwnerToken {
    #[cfg(not(target_os = "android"))]
    _guard: fslock_guard::LockFileGuard,
    #[cfg(target_os = "android")]
    _process: (),
}

#[cfg(not(target_os = "android"))]
#[derive(serde::Serialize, serde::Deserialize)]
struct LockMetadata {
    profile_hash: String,
    control_socket_path: String,
    app_version: String,
    created_at: u64,
}

#[cfg(not(target_os = "android"))]
impl InstanceOwnerToken {
    fn acquire(path: &std::path::Path, socket_path: &str) -> Result<Option<Self>, BlockingStartupError> {
        use std::time::{SystemTime, UNIX_EPOCH};

        let Some(guard) = fslock_guard::LockFileGuard::try_lock(path).map_err(|error| {
            startup_error::instance_lock_io_failed(format!("I/O error acquiring instance lock: {error}"))
        })?
        else {
            return Ok(None);
        };
        let metadata = LockMetadata {
            profile_hash: platform_paths::profile_hash(),
            control_socket_path: socket_path.to_owned(),
            app_version: platform_paths::app_version(),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |time| time.as_secs()),
        };
        serde_json::to_vec(&metadata)
            .map_err(std::io::Error::from)
            .and_then(|bytes| std::fs::write(path, bytes))
            .map_err(|error| {
                startup_error::instance_lock_io_failed(format!("I/O error writing instance lock diagnostics: {error}"))
            })?;
        tracing::info!(path = %path.display(), "Instance lock acquired");
        Ok(Some(Self { _guard: guard }))
    }
}

pub enum ExistingInstancePolicy {
    ActivateWindow(ForegroundActivation),
    NoActivate,
}

impl ExistingInstancePolicy {
    /// A normal cold launch follows the configured visibility. Only an explicit
    /// file selection needs to wait in the inbox for setup and Zone activation.
    fn deliver_initial(
        self,
        activate: &dyn Fn(ForegroundActivation) -> Result<(), String>,
    ) -> Result<(), BlockingStartupError> {
        if let Self::ActivateWindow(request) = self
            && !request.is_window_only()
        {
            activate(request).map_err(startup_error::control_socket_unavailable)?;
        }
        Ok(())
    }
}

pub struct InstanceCoordinator {
    token: InstanceOwnerToken,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    listener: Option<ControlSocketListener>,
}

impl InstanceCoordinator {
    /// Only the owner may proceed to storage startup. A second desktop
    /// process exits after the owner has acknowledged its request.
    pub fn start(
        policy: ExistingInstancePolicy,
        activate: impl Fn(ForegroundActivation) -> Result<(), String> + Send + 'static,
    ) -> Result<Option<Self>, BlockingStartupError> {
        #[cfg(not(target_os = "android"))]
        let lock_path = {
            platform_paths::prepare_runtime_dir().map_err(|error| {
                startup_error::instance_lock_io_failed(format!("Cannot prepare instance directory: {error}"))
            })?;
            let path = platform_paths::lock_file_path();
            // Windows keeps the machine-local lock outside the roaming profile.
            #[cfg(windows)]
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    startup_error::instance_lock_io_failed(format!("Cannot prepare lock directory: {error}"))
                })?;
            }
            path
        };
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let socket_path = platform_paths::control_socket_path()
                .map_err(|error| startup_error::control_socket_unavailable(error.to_string()))?;
            Self::start_at(&lock_path, &socket_path, policy, activate)
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            #[cfg(target_os = "android")]
            let token = InstanceOwnerToken { _process: () };
            #[cfg(target_os = "ios")]
            let token = InstanceOwnerToken::acquire(&lock_path, "")?
                .ok_or_else(|| startup_error::existing_instance_unreachable("Another host owns this profile".into()))?;
            policy.deliver_initial(&activate)?;
            Ok(Some(Self { token }))
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn start_at(
        lock_path: &std::path::Path,
        socket_path: &std::path::Path,
        policy: ExistingInstancePolicy,
        activate: impl Fn(ForegroundActivation) -> Result<(), String> + Send + 'static,
    ) -> Result<Option<Self>, BlockingStartupError> {
        let Some(token) = InstanceOwnerToken::acquire(lock_path, &socket_path.to_string_lossy())? else {
            let request = match policy {
                ExistingInstancePolicy::NoActivate => None,
                ExistingInstancePolicy::ActivateWindow(request) => Some(request),
            };
            control_socket::contact_owner(socket_path, request).map_err(|error| match error {
                ContactError::Unreachable(message) => startup_error::existing_instance_unreachable(message),
                ContactError::ActivationFailed(message) => startup_error::existing_instance_activation_failed(message),
                ContactError::ProtocolMismatch(message) => startup_error::control_socket_protocol_mismatch(message),
            })?;
            return Ok(None);
        };
        policy.deliver_initial(&activate)?;
        let listener = ControlSocketListener::start(&token, socket_path.to_owned(), activate)
            .map_err(|error| startup_error::control_socket_unavailable(format!("{error:#}")))?;
        Ok(Some(Self {
            token,
            listener: Some(listener),
        }))
    }

    pub fn owner_token(&self) -> &InstanceOwnerToken {
        &self.token
    }

    /// Headless closes control intake before draining CLI responses, while
    /// retaining the profile lock until the host has actually finished.
    pub fn stop_listening(&mut self) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if let Some(listener) = self.listener.take() {
            listener.shutdown();
        }
    }
}

impl Drop for InstanceCoordinator {
    fn drop(&mut self) {
        self.stop_listening();
    }
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests {
    use super::*;
    use lianyin_share::structs::lifecycle::BlockingStartupErrorKind;
    use std::path::PathBuf;

    #[test]
    fn coordinator_delivers_cold_and_forwarded_selections_to_one_owner() {
        let (dir, socket) = crate::cli::test_support::socket_path();
        let lock = dir.path().join("instance.lock");
        let (tx, rx) = std::sync::mpsc::channel();
        let open = |files| {
            ExistingInstancePolicy::ActivateWindow(ForegroundActivation {
                files,
                ..Default::default()
            })
        };
        let initial = vec![PathBuf::from("one song.flac")];
        let mut owner = InstanceCoordinator::start_at(&lock, &socket, open(initial.clone()), move |activation| {
            tx.send(activation.files).map_err(|_| "window closed".to_owned())
        })
        .unwrap()
        .unwrap();
        let meta: LockMetadata = serde_json::from_slice(&std::fs::read(&lock).unwrap()).unwrap();
        assert_eq!(meta.profile_hash, platform_paths::profile_hash());
        assert_eq!(meta.control_socket_path, socket.to_string_lossy());
        assert_eq!(meta.app_version, platform_paths::app_version());
        assert_eq!(rx.try_recv().unwrap(), initial);

        let launch =
            |policy| InstanceCoordinator::start_at(&lock, &socket, policy, |_| panic!("only the owner can deliver"));
        assert!(launch(ExistingInstancePolicy::NoActivate).unwrap().is_none());
        assert!(rx.try_recv().is_err());
        let batch = vec!["second song.mp3".into(), "第三首.wav".into()];
        assert!(launch(open(batch.clone())).unwrap().is_none());
        assert_eq!(rx.try_recv().unwrap(), batch);
        assert!(launch(open(Vec::new())).unwrap().is_none());
        assert!(rx.try_recv().unwrap().is_empty());

        drop(rx);
        assert!(
            matches!(launch(open(initial)), Err(error) if error.kind == BlockingStartupErrorKind::ExistingInstanceActivationFailed)
        );
        owner.stop_listening();
        assert!(
            matches!(launch(ExistingInstancePolicy::NoActivate), Err(error) if error.kind == BlockingStartupErrorKind::ExistingInstanceUnreachable)
        );
        drop(owner);
        assert!(launch(ExistingInstancePolicy::NoActivate).unwrap().is_some());
    }

    #[test]
    fn coordinator_blocks_on_lock_io_failure() {
        let (dir, socket) = crate::cli::test_support::socket_path();
        let result = InstanceCoordinator::start_at(
            &dir.path().join("missing/instance.lock"),
            &socket,
            ExistingInstancePolicy::NoActivate,
            |_| unreachable!(),
        );
        assert!(matches!(result, Err(error) if error.kind == BlockingStartupErrorKind::InstanceLockIoFailed));
    }
}
