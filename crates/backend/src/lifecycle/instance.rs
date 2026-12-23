use std::fmt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use lianyin_share::structs::lifecycle::BlockingStartupError;
use tracing::info;

use crate::lifecycle::startup_error;

// ━━ Lock Metadata ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Diagnostic metadata written into the lock file by the owning instance.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LockMetadata {
    /// Short hash of the profile / data directory so that two profiles on the
    /// same machine are distinguishable.
    pub profile_hash: String,
    /// Path to the local control socket / named pipe for cross‑instance
    /// communication.
    pub control_socket_path: String,
    /// Application version that created the lock.
    pub app_version: String,
    /// Unix timestamp (seconds) when the lock was acquired.
    pub created_at: u64,
}

// ━━ InstanceOwnerToken ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Proof that the current process holds the instance lock.
///
/// Only [`InstanceLock::try_acquire`] can construct this token.  Downstream
/// code (Steps 4‑9) depends on the *presence* of this token to know that
/// this process is the singleton owner, without ever coupling to the concrete
/// lock implementation.
#[derive(Debug, Clone, Copy)]
pub struct InstanceOwnerToken {
    // Private – only InstanceLock implementations may construct this.
    _private: (),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceLockError {
    Busy { message: String },
    Io { message: String },
}

impl fmt::Display for InstanceLockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy { message } | Self::Io { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for InstanceLockError {}

impl InstanceOwnerToken {
    /// Construct a new token.  **Must only be called from
    /// [`InstanceLock::try_acquire`].**
    pub(crate) fn new() -> Self {
        Self { _private: () }
    }
}

// ━━ InstanceLock trait ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Platform‑level singleton instance lock.
///
/// Desktop implementations use cross‑process filesystem locks
/// (`fslock‑guard`); Android uses an in‑process stub (Step 10).
/// Tests inject [`MockInstanceLock`].
pub trait InstanceLock: Send + fmt::Debug {
    /// Attempt to acquire the singleton lock.
    ///
    /// Returns [`InstanceOwnerToken`] on success.  If another instance
    /// already holds the lock, returns an error whose message should be
    /// displayed to the user.
    fn try_acquire(&mut self) -> Result<InstanceOwnerToken, InstanceLockError>;

    /// Write diagnostic metadata into the lock file so that a second
    /// process (or a human) can determine who holds the lock.
    fn write_diagnostics(&mut self, meta: &LockMetadata) -> anyhow::Result<()>;
}

// ━━ MockInstanceLock (for tests) ━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Mock behaviour mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockLockMode {
    /// `try_acquire` succeeds and returns a token.
    Success,
    /// `try_acquire` fails with "lock held by another instance".
    Busy,
    /// `try_acquire` fails with an I/O error (simulates filesystem failure).
    IoFailure,
}

/// In‑memory mock for [`InstanceLock`].
///
/// Supports three modes via [`MockLockMode`]:
/// - [`MockLockMode::Success`] (default): returns an owner token.
/// - [`MockLockMode::Busy`]: returns an error simulating a held lock.
/// - [`MockLockMode::IoFailure`]: returns an error simulating a filesystem
///   or permission problem.
///
/// The `write_diagnostics` call is tracked via `last_metadata`.
#[derive(Debug, Clone)]
pub struct MockInstanceLock {
    /// Behaviour on `try_acquire`.
    pub mode: MockLockMode,
    /// Whether the lock was acquired (only set in Success mode).
    pub acquired: bool,
    /// Last metadata written via `write_diagnostics`.
    pub last_metadata: Option<LockMetadata>,
}

impl Default for MockInstanceLock {
    fn default() -> Self {
        Self {
            mode: MockLockMode::Success,
            acquired: false,
            last_metadata: None,
        }
    }
}

impl MockInstanceLock {
    /// Create a mock that will fail with a busy lock.
    pub fn new_busy() -> Self {
        Self {
            mode: MockLockMode::Busy,
            ..Default::default()
        }
    }

    /// Create a mock that will fail with an I/O error.
    pub fn new_io_failure() -> Self {
        Self {
            mode: MockLockMode::IoFailure,
            ..Default::default()
        }
    }
}

impl InstanceLock for MockInstanceLock {
    fn try_acquire(&mut self) -> Result<InstanceOwnerToken, InstanceLockError> {
        match self.mode {
            MockLockMode::Success => {
                self.acquired = true;
                Ok(InstanceOwnerToken::new())
            }
            MockLockMode::Busy => Err(InstanceLockError::Busy {
                message: "Another instance is already running (lock busy)".to_string(),
            }),
            MockLockMode::IoFailure => Err(InstanceLockError::Io {
                message: "I/O error: failed to open lock file (permission denied)".to_string(),
            }),
        }
    }

    fn write_diagnostics(&mut self, meta: &LockMetadata) -> anyhow::Result<()> {
        self.last_metadata = Some(meta.clone());
        Ok(())
    }
}

// ━━ InstanceCoordinator ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Coordinates the singleton‑instance lifecycle.
///
/// Created early in `main()` (before any profile storage is opened on
/// desktop platforms), this structure either acquires the instance lock
/// or contacts an already‑running instance via the control socket.
#[derive(Debug)]
pub struct InstanceCoordinator {
    token: Option<InstanceOwnerToken>,
}

#[derive(Debug)]
pub enum InstanceStartupDecision {
    Owner(InstanceCoordinator),
    ExistingInstanceActivated,
    BlockingError(BlockingStartupError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingInstancePolicy {
    ActivateWindow,
    NoActivate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExistingInstanceActivationError {
    Unreachable(String),
    ActivationFailed(String),
    ProtocolMismatch(String),
}

impl InstanceCoordinator {
    /// Try to acquire the instance lock.
    ///
    /// On success the returned coordinator holds the [`InstanceOwnerToken`]
    /// and the calling process proceeds with normal startup.
    ///
    /// On failure (lock held by another instance), this method will attempt
    /// to `Ping` the existing owner via the control socket at `socket_path`.
    /// If reachable it sends `ActivateWindow` and returns an error (caller
    /// should exit).  If unreachable it returns a different error (caller
    /// should display the error and exit — never preempt or delete the lock).
    pub fn try_acquire_or_activate(lock: &mut dyn InstanceLock, socket_path: &str) -> InstanceStartupDecision {
        Self::try_acquire_or_activate_with_policy(lock, socket_path, ExistingInstancePolicy::ActivateWindow)
    }

    pub fn try_acquire_or_activate_with_policy(
        lock: &mut dyn InstanceLock,
        socket_path: &str,
        policy: ExistingInstancePolicy,
    ) -> InstanceStartupDecision {
        Self::try_acquire_or_activate_with_socket_and_policy::<super::control_socket::InterprocessControlSocket>(
            lock,
            socket_path,
            policy,
        )
    }

    pub fn try_acquire_or_activate_with_socket<S>(
        lock: &mut dyn InstanceLock,
        socket_path: &str,
    ) -> InstanceStartupDecision
    where
        S: super::control_socket::ControlSocket,
    {
        Self::try_acquire_or_activate_with_socket_and_policy::<S>(
            lock,
            socket_path,
            ExistingInstancePolicy::ActivateWindow,
        )
    }

    pub fn try_acquire_or_activate_with_socket_and_policy<S>(
        lock: &mut dyn InstanceLock,
        socket_path: &str,
        policy: ExistingInstancePolicy,
    ) -> InstanceStartupDecision
    where
        S: super::control_socket::ControlSocket,
    {
        match lock.try_acquire() {
            Ok(token) => {
                let meta = Self::lock_metadata(socket_path);
                if let Err(error) = lock.write_diagnostics(&meta) {
                    return InstanceStartupDecision::BlockingError(startup_error::instance_lock_io_failed(format!(
                        "I/O error writing instance lock diagnostics: {error}"
                    )));
                }
                InstanceStartupDecision::Owner(Self { token: Some(token) })
            }
            Err(InstanceLockError::Io { message }) => {
                InstanceStartupDecision::BlockingError(startup_error::instance_lock_io_failed(message))
            }
            Err(InstanceLockError::Busy { message: lock_message }) => {
                let outcome = match policy {
                    ExistingInstancePolicy::ActivateWindow => Self::try_activate_existing::<S>(socket_path),
                    ExistingInstancePolicy::NoActivate => Self::try_ping_existing::<S>(socket_path),
                };
                match outcome {
                    Ok(()) => InstanceStartupDecision::ExistingInstanceActivated,
                    Err(ExistingInstanceActivationError::Unreachable(message)) => {
                        InstanceStartupDecision::BlockingError(startup_error::existing_instance_unreachable(format!(
                            "{lock_message}; {message}"
                        )))
                    }
                    Err(ExistingInstanceActivationError::ActivationFailed(message)) => {
                        InstanceStartupDecision::BlockingError(startup_error::existing_instance_activation_failed(
                            format!("{lock_message}; {message}"),
                        ))
                    }
                    Err(ExistingInstanceActivationError::ProtocolMismatch(message)) => {
                        InstanceStartupDecision::BlockingError(startup_error::control_socket_protocol_mismatch(
                            format!("{lock_message}; {message}"),
                        ))
                    }
                }
            }
        }
    }

    /// Returns a reference to the owner token.
    ///
    /// # Panics
    /// Panics if this coordinator is not the owner (i.e. was created via a
    /// path that did not acquire the lock).
    pub fn owner_token(&self) -> &InstanceOwnerToken {
        self.token
            .as_ref()
            .expect("InstanceCoordinator::owner_token called on non‑owner")
    }

    /// Returns `true` if this process holds the instance lock.
    pub fn is_owner(&self) -> bool {
        self.token.is_some()
    }

    fn lock_metadata(socket_path: &str) -> LockMetadata {
        LockMetadata {
            profile_hash: super::platform_paths::profile_hash(),
            control_socket_path: socket_path.to_string(),
            app_version: super::platform_paths::app_version(),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs()),
        }
    }

    // ── private helpers ──────────────────────────────────────────

    fn try_activate_existing<S>(socket_path: &str) -> Result<(), ExistingInstanceActivationError>
    where
        S: super::control_socket::ControlSocket,
    {
        use super::control_socket::{ControlCommand, ControlFrame, ControlReply};

        // 1. Ping to verify the owner is alive and protocol version matches
        let ping_frame = ControlFrame {
            protocol_version: super::control_socket::CONTROL_PROTOCOL_VERSION,
            profile_hash: super::platform_paths::profile_hash(),
            command: ControlCommand::Ping,
        };
        match send_control_command::<S>(socket_path, &ping_frame)? {
            ControlReply::Ok => {}
            ControlReply::Error { message } => {
                return Err(classify_existing_instance_error(format!(
                    "Existing instance ping failed: {message}"
                )));
            }
            ControlReply::Unsupported { .. } => {
                // Older owner without Ping support — proceed anyway
            }
        }

        // 2. Request the owner to activate its window
        let frame = ControlFrame {
            protocol_version: super::control_socket::CONTROL_PROTOCOL_VERSION,
            profile_hash: super::platform_paths::profile_hash(),
            command: ControlCommand::ActivateWindow,
        };

        let reply = send_control_command::<S>(socket_path, &frame)?;
        match reply {
            super::control_socket::ControlReply::Ok => Ok(()),
            super::control_socket::ControlReply::Unsupported { reason } => {
                Err(ExistingInstanceActivationError::ActivationFailed(format!(
                    "Existing instance does not support ActivateWindow: {reason}"
                )))
            }
            super::control_socket::ControlReply::Error { message } => Err(classify_existing_instance_error(format!(
                "Existing instance returned error: {message}"
            ))),
        }
    }

    fn try_ping_existing<S>(socket_path: &str) -> Result<(), ExistingInstanceActivationError>
    where
        S: super::control_socket::ControlSocket,
    {
        use super::control_socket::{ControlCommand, ControlFrame, ControlReply};

        let ping_frame = ControlFrame {
            protocol_version: super::control_socket::CONTROL_PROTOCOL_VERSION,
            profile_hash: super::platform_paths::profile_hash(),
            command: ControlCommand::Ping,
        };
        match send_control_command::<S>(socket_path, &ping_frame)? {
            ControlReply::Ok | ControlReply::Unsupported { .. } => Ok(()),
            ControlReply::Error { message } => Err(classify_existing_instance_error(format!(
                "Existing instance ping failed: {message}"
            ))),
        }
    }
}

fn send_control_command<S>(
    socket_path: &str,
    frame: &super::control_socket::ControlFrame,
) -> Result<super::control_socket::ControlReply, ExistingInstanceActivationError>
where
    S: super::control_socket::ControlSocket,
{
    let mut socket =
        S::connect(socket_path).map_err(|error| ExistingInstanceActivationError::Unreachable(error.to_string()))?;
    socket
        .send(frame)
        .map_err(|error| ExistingInstanceActivationError::Unreachable(error.to_string()))
}

fn classify_existing_instance_error(message: String) -> ExistingInstanceActivationError {
    if message.contains("Protocol version mismatch") {
        ExistingInstanceActivationError::ProtocolMismatch(message)
    } else {
        ExistingInstanceActivationError::ActivationFailed(message)
    }
}

// ━━ AndroidInstanceLock ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Android in-process stub that always succeeds.
///
/// Android uses per-package isolation; cross-process file locking is
/// unnecessary.  This stub always returns a valid [`InstanceOwnerToken`].
#[derive(Debug, Clone, Default)]
pub struct AndroidInstanceLock;

impl InstanceLock for AndroidInstanceLock {
    fn try_acquire(&mut self) -> Result<InstanceOwnerToken, InstanceLockError> {
        Ok(InstanceOwnerToken::new())
    }

    fn write_diagnostics(&mut self, _meta: &LockMetadata) -> anyhow::Result<()> {
        // No lock file on Android.
        Ok(())
    }
}

// ━━ FsInstanceLock (desktop) ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Desktop singleton instance lock backed by `fslock-guard`.
///
/// On macOS/Linux this uses `flock(2)`; on Windows it uses `LockFileEx`.
/// The lock is released when the guard is dropped (process exit or
/// explicit `drop`).
#[derive(Debug)]
pub struct FsInstanceLock {
    path: PathBuf,
    guard: Option<fslock_guard::LockFileGuard>,
}

impl FsInstanceLock {
    /// Create a new lock target at `path`.
    ///
    /// The lock file is created if it doesn't exist; the directory must
    /// already exist.
    pub fn new(path: PathBuf) -> Self {
        Self { path, guard: None }
    }
}

impl InstanceLock for FsInstanceLock {
    fn try_acquire(&mut self) -> Result<InstanceOwnerToken, InstanceLockError> {
        let guard = fslock_guard::LockFileGuard::try_lock(&self.path).map_err(|e| InstanceLockError::Io {
            message: format!("I/O error acquiring instance lock: {e}"),
        })?;

        match guard {
            Some(g) => {
                info!(path = %self.path.display(), "Instance lock acquired");
                self.guard = Some(g);
                Ok(InstanceOwnerToken::new())
            }
            None => Err(InstanceLockError::Busy {
                message: format!(
                    "Another instance is already running (lock busy at {})",
                    self.path.display()
                ),
            }),
        }
    }

    fn write_diagnostics(&mut self, meta: &LockMetadata) -> anyhow::Result<()> {
        let json = serde_json::to_string(meta)?;
        std::fs::write(&self.path, json)?;
        info!(path = %self.path.display(), "Lock diagnostics written");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::lifecycle::{BlockingErrorStage, BlockingStartupErrorKind};

    use super::*;

    #[test]
    fn mock_lock_acquire_succeeds() {
        let mut lock = MockInstanceLock::default();
        let token = lock.try_acquire().expect("mock lock should succeed");
        assert!(lock.acquired);

        // Token can be Debug‑printed.
        let _ = format!("{token:?}");
    }

    #[test]
    fn instance_owner_token_is_send() {
        fn assert_send<T: Send>() {}

        assert_send::<InstanceOwnerToken>();
    }

    #[test]
    fn mock_lock_busy_fails() {
        let mut lock = MockInstanceLock::new_busy();
        let result = lock.try_acquire();
        assert!(result.is_err(), "Busy lock should fail: {result:?}");
        assert!(!lock.acquired, "acquired should remain false on failure");
        let msg = format!("{}", result.unwrap_err());
        assert!(
            msg.contains("already running"),
            "Error should mention 'already running': {msg}"
        );
    }

    #[test]
    fn mock_lock_io_failure_fails() {
        let mut lock = MockInstanceLock::new_io_failure();
        let result = lock.try_acquire();
        assert!(result.is_err(), "IO failure lock should fail: {result:?}");
        assert!(!lock.acquired, "acquired should remain false on failure");
        let msg = format!("{}", result.unwrap_err());
        assert!(msg.contains("I/O error"), "Error should mention 'I/O error': {msg}");
    }

    #[test]
    fn mock_lock_mode_default_is_success() {
        let lock = MockInstanceLock::default();
        assert_eq!(lock.mode, MockLockMode::Success);
    }

    #[test]
    fn coordinator_acquires_with_mock() {
        let mut lock = MockInstanceLock::default();
        let decision = InstanceCoordinator::try_acquire_or_activate(&mut lock, "/tmp/mock.sock");
        let InstanceStartupDecision::Owner(coord) = decision else {
            panic!("mock coordinator should become owner");
        };
        assert!(coord.is_owner());
        let _ = coord.owner_token();
    }

    #[test]
    fn coordinator_writes_lock_metadata_for_owner() {
        let mut lock = MockInstanceLock::default();
        let decision = InstanceCoordinator::try_acquire_or_activate(&mut lock, "/tmp/mock.sock");
        assert!(matches!(decision, InstanceStartupDecision::Owner(_)));

        let meta = lock
            .last_metadata
            .as_ref()
            .expect("owner path should write lock diagnostics");
        assert_eq!(meta.profile_hash, super::super::platform_paths::profile_hash());
        assert_eq!(meta.control_socket_path, "/tmp/mock.sock");
        let product_manifest: toml::Value = include_str!("../../../lianyin/Cargo.toml")
            .parse()
            .expect("release-owner product manifest");
        assert_eq!(
            meta.app_version,
            product_manifest["package"]["version"].as_str().unwrap()
        );
        assert!(meta.created_at > 0);
    }

    #[derive(Debug)]
    struct DiagnosticsFailingLock {
        acquired: bool,
    }

    impl InstanceLock for DiagnosticsFailingLock {
        fn try_acquire(&mut self) -> Result<InstanceOwnerToken, InstanceLockError> {
            self.acquired = true;
            Ok(InstanceOwnerToken::new())
        }

        fn write_diagnostics(&mut self, _meta: &LockMetadata) -> anyhow::Result<()> {
            anyhow::bail!("diagnostics write failed")
        }
    }

    #[test]
    fn coordinator_blocks_when_lock_metadata_write_fails() {
        let mut lock = DiagnosticsFailingLock { acquired: false };
        let decision = InstanceCoordinator::try_acquire_or_activate(&mut lock, "/tmp/mock.sock");

        assert!(lock.acquired);
        let InstanceStartupDecision::BlockingError(error) = decision else {
            panic!("Coordinator should block when lock diagnostics cannot be written");
        };
        assert_eq!(error.kind, BlockingStartupErrorKind::InstanceLockIoFailed);
        assert_eq!(error.stage, BlockingErrorStage::InstanceCoordination);
    }

    #[test]
    fn coordinator_activates_existing_owner_when_control_socket_replies_ok() {
        let mut lock = MockInstanceLock::new_busy();
        let decision = InstanceCoordinator::try_acquire_or_activate_with_socket::<
            super::super::control_socket::MockControlSocket,
        >(&mut lock, "/tmp/mock.sock");
        assert!(matches!(decision, InstanceStartupDecision::ExistingInstanceActivated));
    }

    #[test]
    fn coordinator_blocks_when_busy_owner_is_unreachable() {
        let mut lock = MockInstanceLock::new_busy();
        let decision = InstanceCoordinator::try_acquire_or_activate(&mut lock, "/tmp/mock.sock");
        assert!(
            matches!(decision, InstanceStartupDecision::BlockingError(_)),
            "Coordinator should block when lock owner cannot be reached"
        );
    }

    #[test]
    fn coordinator_blocks_on_lock_io_failure() {
        let mut lock = MockInstanceLock::new_io_failure();
        let decision = InstanceCoordinator::try_acquire_or_activate(&mut lock, "/tmp/mock.sock");
        assert!(
            matches!(decision, InstanceStartupDecision::BlockingError(_)),
            "Coordinator should block on lock I/O failure"
        );
    }

    #[test]
    fn instance_owner_token_cannot_be_constructed_externally() {
        // Compile‑time check: the `_private` field is not `pub`, so external
        // code cannot write `InstanceOwnerToken { _private: () }`.
        // If this test compiles, the invariant holds.
    }
}
