use std::sync::{Arc, Mutex};

use anyhow::Result;

pub(crate) trait MulticastLockGuard: Send {
    fn release(&mut self);
}

pub(crate) trait MulticastLockProvider: Send + Sync {
    #[cfg_attr(
        not(any(test, target_os = "android")),
        expect(dead_code, reason = "Only Android acquires multicast locks")
    )]
    fn acquire(&self) -> Result<Box<dyn MulticastLockGuard>>;
}

pub(crate) struct EnhancedScanController {
    #[cfg_attr(
        not(any(test, target_os = "android")),
        expect(dead_code, reason = "Retain the platform provider for the controller lifetime")
    )]
    provider: Arc<dyn MulticastLockProvider>,
    state: Mutex<ControllerState>,
}

pub(crate) struct EnhancedScanShutdownGuard {
    controller: Arc<EnhancedScanController>,
}

pub(crate) struct EnhancedScanNetworkOwner {
    controller: Arc<EnhancedScanController>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnhancedScanLifecycle {
    Dormant,
    Enabled,
    Stopping,
    Stopped,
}

struct ControllerState {
    lifecycle: EnhancedScanLifecycle,
    guard: Option<Box<dyn MulticastLockGuard>>,
}

impl EnhancedScanController {
    pub(crate) fn new(provider: Arc<dyn MulticastLockProvider>) -> Self {
        Self {
            provider,
            state: Mutex::new(ControllerState {
                lifecycle: EnhancedScanLifecycle::Dormant,
                guard: None,
            }),
        }
    }

    pub(crate) fn platform() -> Self {
        Self::new(crate::platform::android_multicast_lock::provider())
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn set_enabled(&self, enabled: bool, persist: impl FnOnce(bool) -> Result<()>) -> Result<bool> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if matches!(
            state.lifecycle,
            EnhancedScanLifecycle::Stopping | EnhancedScanLifecycle::Stopped
        ) {
            anyhow::bail!("enhanced scan runtime is stopping");
        }
        if enabled {
            if state.lifecycle == EnhancedScanLifecycle::Enabled {
                return Ok(true);
            }
            let mut guard = match self.provider.acquire() {
                Ok(guard) => guard,
                Err(acquire_error) => {
                    if let Err(correction_error) = persist(false) {
                        tracing::warn!(
                            operation = "correct_enhanced_scan_setting",
                            reason = %correction_error,
                            "Failed to correct enhanced scan setting"
                        );
                    }
                    return Err(acquire_error);
                }
            };
            if let Err(error) = persist(true) {
                guard.release();
                return Err(error);
            }
            state.guard = Some(guard);
            state.lifecycle = EnhancedScanLifecycle::Enabled;
            Ok(true)
        } else {
            if state.lifecycle == EnhancedScanLifecycle::Dormant {
                persist(false)?;
                return Ok(false);
            }
            persist(false)?;
            if let Some(mut guard) = state.guard.take() {
                guard.release();
            }
            state.lifecycle = EnhancedScanLifecycle::Dormant;
            Ok(false)
        }
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn startup(&self, enabled: bool, correct: impl FnOnce(bool) -> Result<()>) -> bool {
        if !enabled {
            return false;
        }
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        match self.provider.acquire() {
            Ok(guard) => {
                state.guard = Some(guard);
                state.lifecycle = EnhancedScanLifecycle::Enabled;
                true
            }
            Err(error) => {
                tracing::warn!(operation = "acquire_multicast_lock", reason = %error, "Enhanced scan unavailable");
                if let Err(error) = correct(false) {
                    tracing::warn!(operation = "correct_enhanced_scan_setting", reason = %error, "Failed to correct enhanced scan setting");
                }
                false
            }
        }
    }

    pub(crate) fn effective_enabled(&self) -> bool {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).lifecycle == EnhancedScanLifecycle::Enabled
    }

    pub(crate) fn begin_shutdown(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        Self::mark_stopping(&mut state);
    }

    #[cfg(test)]
    pub(crate) fn try_begin_shutdown(&self) -> bool {
        match self.state.try_lock() {
            Ok(mut state) => {
                Self::mark_stopping(&mut state);
                true
            }
            Err(std::sync::TryLockError::WouldBlock) => false,
            Err(std::sync::TryLockError::Poisoned(error)) => {
                let mut state = error.into_inner();
                Self::mark_stopping(&mut state);
                true
            }
        }
    }

    fn mark_stopping(state: &mut ControllerState) {
        if !matches!(state.lifecycle, EnhancedScanLifecycle::Stopped) {
            state.lifecycle = EnhancedScanLifecycle::Stopping;
        }
    }

    pub(crate) fn begin_shutdown_guard(self: &Arc<Self>) -> EnhancedScanShutdownGuard {
        self.begin_shutdown();
        EnhancedScanShutdownGuard {
            controller: self.clone(),
        }
    }

    pub(crate) fn finish_shutdown(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mut guard) = state.guard.take() {
            guard.release();
        }
        state.lifecycle = EnhancedScanLifecycle::Stopped;
    }
}

impl EnhancedScanNetworkOwner {
    pub(crate) fn new(controller: Arc<EnhancedScanController>) -> Self {
        Self { controller }
    }

    pub(crate) fn controller(&self) -> &Arc<EnhancedScanController> {
        &self.controller
    }
}

impl Drop for EnhancedScanNetworkOwner {
    fn drop(&mut self) {
        self.controller.begin_shutdown();
        self.controller.finish_shutdown();
    }
}

impl Drop for EnhancedScanShutdownGuard {
    fn drop(&mut self) {
        self.controller.finish_shutdown();
    }
}

impl Drop for EnhancedScanController {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|error| error.into_inner());
        if let Some(mut guard) = state.guard.take() {
            guard.release();
        }
        state.lifecycle = EnhancedScanLifecycle::Stopped;
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Barrier, Mutex, mpsc},
        thread,
    };

    use anyhow::anyhow;

    use super::*;

    #[derive(Default)]
    struct Probe {
        acquired: usize,
        released: usize,
        fail_acquire: bool,
        events: Vec<&'static str>,
    }

    struct FakeProvider(Arc<Mutex<Probe>>);
    struct FakeGuard(Arc<Mutex<Probe>>, bool);

    impl MulticastLockProvider for FakeProvider {
        fn acquire(&self) -> Result<Box<dyn MulticastLockGuard>> {
            let mut probe = self.0.lock().unwrap();
            probe.events.push("acquire");
            if probe.fail_acquire {
                return Err(anyhow!("injected acquire failure"));
            }
            probe.acquired += 1;
            drop(probe);
            Ok(Box::new(FakeGuard(self.0.clone(), false)))
        }
    }

    impl MulticastLockGuard for FakeGuard {
        fn release(&mut self) {
            if !self.1 {
                let mut probe = self.0.lock().unwrap();
                probe.released += 1;
                probe.events.push("release");
                self.1 = true;
            }
        }
    }

    impl Drop for FakeGuard {
        fn drop(&mut self) {
            self.release();
        }
    }

    fn fixture(fail_acquire: bool) -> (EnhancedScanController, Arc<Mutex<Probe>>) {
        let probe = Arc::new(Mutex::new(Probe {
            fail_acquire,
            ..Probe::default()
        }));
        let controller = EnhancedScanController::new(Arc::new(FakeProvider(probe.clone())));
        (controller, probe)
    }

    #[test]
    fn enhanced_scan_enable_acquires_once_and_commits_after_persist() {
        let (controller, probe) = fixture(false);
        assert!(
            controller
                .set_enabled(true, |_| {
                    probe.lock().unwrap().events.push("persist");
                    Ok(())
                })
                .unwrap()
        );
        assert!(
            controller
                .set_enabled(true, |_| panic!("already enabled must not persist"))
                .unwrap()
        );
        let probe = probe.lock().unwrap();
        assert_eq!(probe.acquired, 1);
        assert_eq!(probe.events, ["acquire", "persist"]);
    }

    #[test]
    fn enhanced_scan_enable_persist_failure_releases_provisional_guard() {
        let (controller, probe) = fixture(false);
        assert!(controller.set_enabled(true, |_| Err(anyhow!("write failed"))).is_err());
        let probe = probe.lock().unwrap();
        assert_eq!((probe.acquired, probe.released), (1, 1));
        assert!(!controller.effective_enabled());
    }

    #[test]
    fn enhanced_scan_acquire_failure_projects_false_and_attempts_correction() {
        let (startup_controller, startup_probe) = fixture(true);
        let startup_corrected = Arc::new(Mutex::new(Vec::new()));
        let startup_corrected_out = startup_corrected.clone();
        assert!(!startup_controller.startup(true, move |value| {
            startup_corrected_out.lock().unwrap().push(value);
            Ok(())
        }));
        assert_eq!(*startup_corrected.lock().unwrap(), [false]);
        assert_eq!(startup_probe.lock().unwrap().acquired, 0);

        let (runtime_controller, runtime_probe) = fixture(true);
        let runtime_corrected = Arc::new(Mutex::new(Vec::new()));
        let runtime_corrected_out = runtime_corrected.clone();
        let error = runtime_controller
            .set_enabled(true, move |value| {
                runtime_corrected_out.lock().unwrap().push(value);
                Err(anyhow!("injected correction failure"))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "injected acquire failure");
        assert_eq!(*runtime_corrected.lock().unwrap(), [false]);
        assert!(!runtime_controller.effective_enabled());
        assert_eq!(runtime_probe.lock().unwrap().acquired, 0);
    }

    #[test]
    fn enhanced_scan_disable_persist_failure_keeps_guard() {
        let (controller, probe) = fixture(false);
        controller.set_enabled(true, |_| Ok(())).unwrap();
        assert!(controller.set_enabled(false, |_| Err(anyhow!("write failed"))).is_err());
        assert!(controller.effective_enabled());
        assert_eq!(probe.lock().unwrap().released, 0);
    }

    #[test]
    fn enhanced_scan_shutdown_fences_late_enable_and_releases_once() {
        let (controller, probe) = fixture(false);
        let controller = Arc::new(controller);
        let persist_release = Arc::new(Barrier::new(2));
        let persist_release_for_enable = persist_release.clone();
        let (persist_entered_tx, persist_entered_rx) = mpsc::channel();
        let enable_controller = controller.clone();
        let enable = thread::spawn(move || {
            enable_controller
                .set_enabled(true, |_| {
                    persist_entered_tx.send(()).unwrap();
                    persist_release_for_enable.wait();
                    Ok(())
                })
                .unwrap();
        });
        persist_entered_rx.recv().unwrap();

        let late_clone = controller.clone();
        assert!(
            !controller.try_begin_shutdown(),
            "shutdown must not acquire the mutation gate held by in-flight enable"
        );

        persist_release.wait();
        enable.join().unwrap();
        let shutdown_guard = controller.begin_shutdown_guard();
        drop(shutdown_guard);
        assert!(late_clone.set_enabled(true, |_| Ok(())).is_err());
        controller.finish_shutdown();
        assert_eq!(probe.lock().unwrap().released, 1);

        let (owner_controller, owner_probe) = fixture(false);
        let owner_controller = Arc::new(owner_controller);
        owner_controller.set_enabled(true, |_| Ok(())).unwrap();
        let owner = EnhancedScanNetworkOwner::new(owner_controller.clone());
        drop(owner);
        assert!(owner_controller.set_enabled(true, |_| Ok(())).is_err());
        assert!(!owner_controller.effective_enabled());
        assert_eq!(owner_probe.lock().unwrap().released, 1);
    }

    #[test]
    fn enhanced_scan_network_disabled_persists_without_acquire() {
        let (_controller, probe) = fixture(false);
        let mut persisted = false;
        super::persist_without_runtime(true, |value| {
            persisted = value;
            Ok(())
        })
        .unwrap();
        assert!(persisted);
        assert_eq!(probe.lock().unwrap().acquired, 0);
    }

    #[cfg(not(feature = "local-preview"))]
    include!("private_tests/enhanced_scan.rs");
}

#[cfg(any(test, target_os = "android"))]
pub(crate) fn persist_without_runtime(enabled: bool, persist: impl FnOnce(bool) -> Result<()>) -> Result<bool> {
    persist(enabled)?;
    Ok(enabled)
}
