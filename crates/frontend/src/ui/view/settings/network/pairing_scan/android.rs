use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};

use bevy::window::RawHandleWrapper;
use jni::{
    Env, EnvUnowned, jni_sig, jni_str,
    objects::{JClass, JObject, JString},
    sys::{jint, jlong},
    vm::JavaVM,
};
use tokio::sync::oneshot;

use super::ScanOutcome;

static NEXT_SCAN: AtomicU64 = AtomicU64::new(1);
static ACTIVE_SCAN: Mutex<Option<PendingScan>> = Mutex::new(None);

struct PendingScan {
    id: u64,
    activity_generation: u64,
    result: oneshot::Sender<ScanOutcome>,
}

struct ScanGuard {
    id: u64,
    generation: u64,
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        if take_scan(self.id, self.generation).is_none() {
            return;
        }
        let _ = with_activity(|env, activity| {
            env.call_method(
                activity,
                jni_str!("cancelPairingScan"),
                jni_sig!((request: long, generation: long) -> void),
                &[(self.id as jlong).into(), (self.generation as jlong).into()],
            )?;
            Ok(())
        });
    }
}

pub(in super::super) async fn scan(_window: RawHandleWrapper) -> ScanOutcome {
    let generation = lianyin_device_name::current_activity_generation();
    if generation == 0 {
        return ScanOutcome::Unavailable;
    }
    let id = NEXT_SCAN.fetch_add(1, Ordering::Relaxed);
    let (result, receipt) = oneshot::channel();
    {
        let mut active = ACTIVE_SCAN.lock().unwrap_or_else(PoisonError::into_inner);
        if active.is_some() {
            return ScanOutcome::Unavailable;
        }
        *active = Some(PendingScan {
            id,
            activity_generation: generation,
            result,
        });
    }
    let _guard = ScanGuard { id, generation };
    let started = with_activity(|env, activity| {
        env.call_method(
            activity,
            jni_str!("startPairingScan"),
            jni_sig!((request: long, generation: long) -> void),
            &[(id as jlong).into(), (generation as jlong).into()],
        )?;
        Ok(())
    });
    if started.is_none() {
        return ScanOutcome::Unavailable;
    }
    receipt.await.unwrap_or(ScanOutcome::Cancelled)
}

pub(crate) fn copy_to_clipboard(value: &str) -> bool {
    with_activity(|env, activity| {
        let text = env.new_string(value)?;
        env.call_method(
            activity,
            jni_str!("copyPairingText"),
            jni_sig!((value: java.lang.String) -> boolean),
            &[(&text).into()],
        )?
        .z()
    })
    .unwrap_or(false)
}

fn with_activity<T>(
    call: impl for<'local> FnOnce(&mut Env<'local>, &JObject<'local>) -> jni::errors::Result<T>,
) -> Option<T> {
    let app = bevy::android::ANDROID_APP.get()?;
    // SAFETY: AndroidApp owns both the Java VM and its activity global reference.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    let result = vm.attach_current_thread(|env| {
        let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) };
        call(env, &activity)
    });
    std::mem::forget(vm);
    result.ok()
}

fn take_scan(id: u64, generation: u64) -> Option<PendingScan> {
    let mut active = ACTIVE_SCAN.lock().unwrap_or_else(PoisonError::into_inner);
    if active
        .as_ref()
        .is_some_and(|scan| scan.id == id && scan.activity_generation == generation)
    {
        active.take()
    } else {
        None
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOnPairingScanResult<'caller>(
    mut unowned_env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    id: jlong,
    generation: jlong,
    result: jint,
    text: JString<'caller>,
) {
    let Some(scan) = take_scan(id as u64, generation as u64) else {
        return;
    };
    let outcome = match result {
        0 => ScanOutcome::Cancelled,
        1 => {
            let mut outcome = ScanOutcome::Unavailable;
            let _ = unowned_env.with_env(|env| -> jni::errors::Result<()> {
                outcome = ScanOutcome::Text(text.try_to_string(env)?);
                Ok(())
            });
            outcome
        }
        2 => ScanOutcome::PermissionDenied,
        _ => ScanOutcome::Unavailable,
    };
    let _ = scan.result.send(outcome);
}
