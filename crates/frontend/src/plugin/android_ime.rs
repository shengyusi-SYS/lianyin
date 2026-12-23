//! The Java callback publishes GameTextInput state before ringing the same UI
//! doorbell as async results. Text remains owned by GameActivity/the editor.
use std::{
    sync::{Mutex, PoisonError},
    task::Waker,
};

#[cfg(target_os = "android")]
use jni::{EnvUnowned, objects::JClass, sys::jlong};

struct InputWake(Mutex<Option<Waker>>);

impl InputWake {
    fn register(&self, waker: &Waker) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(waker.clone());
    }

    fn notify(&self) {
        // Retain the registration for repeated edits, and release the lock
        // before sending through the window proxy. A new App replaces it.
        let waker = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

#[cfg(target_os = "android")]
static INPUT_WAKE: InputWake = InputWake(Mutex::new(None));

#[cfg(target_os = "android")]
pub(crate) fn register(waker: &Waker) {
    INPUT_WAKE.register(waker);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOnTextInputChanged<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    generation: jlong,
) {
    if generation as u64 == lianyin_device_name::current_activity_generation()
        && crate::application_visibility::current_visibility()
            != crate::application_visibility::ActivityVisibility::Hidden
    {
        INPUT_WAKE.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        task::Wake,
    };

    #[derive(Default)]
    struct Count(AtomicUsize);
    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    // T1: an isolated registration, with real std Wakers; no JNI or global state.
    #[test]
    fn native_input_wakes_repeatedly_and_replaces_previous_host() {
        let wake = InputWake(Mutex::new(None));
        wake.notify();
        let old = Arc::new(Count::default());
        wake.register(&Waker::from(old.clone()));
        for _ in 0..3 {
            wake.notify();
        }
        assert_eq!(old.0.load(Ordering::Relaxed), 3);
        let new = Arc::new(Count::default());
        wake.register(&Waker::from(new.clone()));
        wake.notify();
        wake.notify();
        assert_eq!(new.0.load(Ordering::Relaxed), 2);
        assert_eq!(old.0.load(Ordering::Relaxed), 3);
    }
}
