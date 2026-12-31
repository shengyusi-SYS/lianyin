use std::{
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub type FrontendWakeCallback = Arc<dyn Fn() -> Result<(), String> + Send + Sync + 'static>;

/// One activation from the OS. An empty request just brings the window forward.
/// Mobile document providers can reject some items before we have local paths.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ForegroundActivation {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PathBuf>,
    #[serde(default)]
    pub skipped_files: usize,
}

impl ForegroundActivation {
    /// Even a completely unreadable selection needs a visible error.
    pub fn is_window_only(&self) -> bool {
        self.files.is_empty() && self.skipped_files == 0
    }
}

#[derive(Clone, Default)]
pub struct FrontendWakeHandle {
    callback: Arc<Mutex<Option<FrontendWakeCallback>>>,
}

impl fmt::Debug for FrontendWakeHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrontendWakeHandle").finish_non_exhaustive()
    }
}

impl FrontendWakeHandle {
    pub fn register<F>(&self, callback: F) -> Result<(), String>
    where
        F: Fn() -> Result<(), String> + Send + Sync + 'static,
    {
        let mut slot = self
            .callback
            .lock()
            .map_err(|_| "frontend wake callback lock poisoned".to_string())?;
        *slot = Some(Arc::new(callback));
        Ok(())
    }

    pub fn clear(&self) -> Result<(), String> {
        let mut slot = self
            .callback
            .lock()
            .map_err(|_| "frontend wake callback lock poisoned".to_string())?;
        *slot = None;
        Ok(())
    }

    pub fn wake(&self) -> Result<(), String> {
        let callback = {
            let slot = self
                .callback
                .lock()
                .map_err(|_| "frontend wake callback lock poisoned".to_string())?;
            slot.clone()
                .ok_or_else(|| "frontend wake callback not registered".to_string())?
        };
        callback()
    }
}

#[cfg(test)]
mod tests {
    use super::FrontendWakeHandle;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn wake_calls_registered_callback() {
        let handle = FrontendWakeHandle::default();
        let count = Arc::new(AtomicUsize::new(0));
        let observed = count.clone();
        handle
            .register(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .expect("callback registration should succeed");

        assert!(handle.wake().is_ok());
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn wake_fails_when_callback_missing() {
        let handle = FrontendWakeHandle::default();

        let error = handle.wake().expect_err("wake should fail without callback");

        assert!(error.contains("not registered"));
    }

    #[test]
    fn callback_can_clear_handle_without_deadlock() {
        let handle = FrontendWakeHandle::default();
        let callback_handle = handle.clone();
        handle
            .register(move || {
                callback_handle.clear()?;
                Ok(())
            })
            .expect("callback registration should succeed");

        assert!(handle.wake().is_ok());
        assert!(
            handle
                .wake()
                .expect_err("callback should be cleared")
                .contains("not registered")
        );
    }
}
