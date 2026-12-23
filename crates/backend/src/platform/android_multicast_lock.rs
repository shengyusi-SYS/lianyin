use std::sync::Arc;

use anyhow::{Result, anyhow};

#[cfg(target_os = "android")]
use anyhow::Context;
#[cfg(target_os = "android")]
use jni::{jni_sig, jni_str};

use crate::lifecycle::network::enhanced_scan::{MulticastLockGuard, MulticastLockProvider};

pub(crate) fn provider() -> Arc<dyn MulticastLockProvider> {
    Arc::new(PlatformMulticastLockProvider)
}

struct PlatformMulticastLockProvider;

#[cfg(not(target_os = "android"))]
impl MulticastLockProvider for PlatformMulticastLockProvider {
    fn acquire(&self) -> Result<Box<dyn MulticastLockGuard>> {
        Err(anyhow!("enhanced scan is unsupported on this platform"))
    }
}

#[cfg(target_os = "android")]
struct AndroidMulticastLockGuard {
    vm: jni::JavaVM,
    lock: Option<jni::objects::Global<jni::objects::JObject<'static>>>,
}

#[cfg(target_os = "android")]
impl MulticastLockGuard for AndroidMulticastLockGuard {
    fn release(&mut self) {
        let Some(lock) = self.lock.take() else {
            return;
        };
        let result = self.vm.attach_current_thread(|env| {
            env.call_method(lock.as_ref(), jni_str!("release"), jni_sig!(() -> void), &[])
                .map(|_| ())
        });
        if let Err(error) = result {
            tracing::warn!(operation = "release_multicast_lock", reason = %error, "Enhanced scan lock release failed");
        }
    }
}

#[cfg(target_os = "android")]
impl Drop for AndroidMulticastLockGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(target_os = "android")]
impl MulticastLockProvider for PlatformMulticastLockProvider {
    fn acquire(&self) -> Result<Box<dyn MulticastLockGuard>> {
        use jni::objects::{JObject, JValue};

        let context = std::panic::catch_unwind(ndk_context::android_context)
            .map_err(|_| anyhow!("Android application context is unavailable"))?;
        if context.vm().is_null() || context.context().is_null() {
            return Err(anyhow!("Android application context is unavailable"));
        }
        let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) };
        let raw_context = context.context().cast();
        let lock = vm.attach_current_thread(|env| -> Result<_> {
            let app = unsafe { env.as_cast_raw::<jni::objects::Global<JObject<'static>>>(&raw_context) }
                .context("borrow Android application context")?;
            let service_name = env.new_string("wifi").context("create wifi service name")?;
            let manager = env
                .call_method(
                    &app,
                    jni_str!("getSystemService"),
                    jni_sig!((name: java.lang.String) -> java.lang.Object),
                    &[JValue::Object(service_name.as_ref())],
                )
                .context("get wifi service")?
                .l()
                .context("read wifi service")?;
            if manager.is_null() {
                return Err(anyhow!("WifiManager is unavailable"));
            }
            let tag = env
                .new_string("lianyin-enhanced-scan")
                .context("create multicast lock tag")?;
            let lock = env
                .call_method(
                    &manager,
                    jni_str!("createMulticastLock"),
                    jni_sig!((tag: java.lang.String) -> android.net.wifi.WifiManager::MulticastLock),
                    &[JValue::Object(tag.as_ref())],
                )
                .context("create multicast lock")?
                .l()
                .context("read multicast lock")?;
            env.call_method(
                &lock,
                jni_str!("setReferenceCounted"),
                jni_sig!((enabled: boolean) -> void),
                &[JValue::Bool(false)],
            )
            .context("configure multicast lock")?;
            // Retain the Java object before acquiring it so a failed GlobalRef
            // allocation cannot leave an acquired lock without a Rust guard.
            let lock = env.new_global_ref(lock).context("retain multicast lock")?;
            env.call_method(lock.as_ref(), jni_str!("acquire"), jni_sig!(() -> void), &[])
                .context("acquire multicast lock")?;
            Ok(lock)
        })?;
        Ok(Box::new(AndroidMulticastLockGuard { vm, lock: Some(lock) }))
    }
}
