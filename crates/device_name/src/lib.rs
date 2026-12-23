//! 跨平台设备名检测
//!
//! - **Desktop** (macOS/Windows/Linux): 通过 whoami 获取用户设定的设备名
//! - **Android**: 通过 JNI 获取，优先级：BluetoothAdapter.getName() → Settings.Global/System.device_name
//!   → Settings.Secure.bluetooth_name → Build.MODEL

use std::sync::OnceLock;

#[cfg(target_os = "android")]
use std::sync::RwLock;

/// Android 设备名（由启动阶段 JNI 获取后设入，蓝牙权限回调后可更新）
#[cfg(target_os = "android")]
static ANDROID_DEVICE_NAME: RwLock<Option<String>> = RwLock::new(None);

/// Android Safe Area Insets（物理像素），由 JNI WindowInsets 回调设入。
#[cfg(target_os = "android")]
static SAFE_AREA_INSETS: RwLock<SafeAreaInsetCache> = RwLock::new(SafeAreaInsetCache::new());

#[cfg(target_os = "android")]
#[derive(Clone, Copy)]
struct AndroidRuntimeContext {
    vm_ptr: usize,
    activity_ptr: usize,
}

/// Android runtime context used by startup recovery permission checks.
#[cfg(target_os = "android")]
static ANDROID_RUNTIME_CONTEXT: RwLock<Option<AndroidRuntimeContext>> = RwLock::new(None);

/// One pending commercial OIDC callback delivered by the active Android activity.
#[cfg(target_os = "android")]
static PENDING_COMMERCIAL_OIDC_CALLBACK: RwLock<Option<(String, u64)>> = RwLock::new(None);

/// 设备名变更回调（蓝牙权限获取后触发）。
/// 使用 OnceLock 因为回调只注册一次，无需运行时锁。
static ON_NAME_CHANGED: OnceLock<Box<dyn Fn(String) + Send + Sync>> = OnceLock::new();

/// Activity 创建代数（Android），用于去重 Activity 重建时的旧回调。
#[cfg(target_os = "android")]
static ACTIVITY_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 注册设备名变更回调。backend 启动时调用一次，回调中处理 identity.json 更新。
pub fn register_name_changed_callback(f: impl Fn(String) + Send + Sync + 'static) {
    let _ = ON_NAME_CHANGED.set(Box::new(f));
}

/// 获取系统设备名，用于 P2P 发现时的默认显示名称。
#[cfg(not(target_os = "android"))]
pub fn system_device_name() -> String {
    whoami::devicename().unwrap_or_else(|_| whoami::hostname().unwrap_or_else(|_| "Unknown Device".to_string()))
}

/// 获取系统设备名（Android），从 RwLock 读取缓存值。
#[cfg(target_os = "android")]
pub fn system_device_name() -> String {
    ANDROID_DEVICE_NAME
        .read()
        .ok()
        .and_then(|guard| guard.clone())
        .unwrap_or_else(|| "Android Device".to_string())
}

/// 在 Android 启动阶段调用，通过 JNI 探测用户设置的设备名并缓存。
///
/// 优先级：
/// 1. `BluetoothAdapter.getName()` — 最可靠，所有 ROM 改名都会同步蓝牙名
/// 2. `Settings.Global.device_name` — AOSP / Samsung 标准
/// 3. `Settings.System.device_name` — 部分 ROM
/// 4. `Settings.Secure.bluetooth_name` — 部分旧 ROM
/// 5. `Build.MODEL` — 最终 fallback
///
/// # Arguments
/// * `vm_ptr` - `android_app.vm_as_ptr()` 的原始指针
/// * `activity_ptr` - `android_app.activity_as_ptr()` 的原始指针
///
/// # Returns
/// `Ok(())` 设备名已缓存, `Err(String)` 获取失败的描述
#[cfg(target_os = "android")]
pub fn init_android_device_name(
    vm_ptr: *mut std::ffi::c_void,
    activity_ptr: *mut std::ffi::c_void,
) -> Result<(), String> {
    let name = detect_android_device_name(vm_ptr, activity_ptr)?;
    if let Ok(mut guard) = ANDROID_DEVICE_NAME.write() {
        *guard = Some(name);
    }
    Ok(())
}

/// 非 Android 平台的空操作
#[cfg(not(target_os = "android"))]
pub fn init_android_device_name(
    _vm_ptr: *mut std::ffi::c_void,
    _activity_ptr: *mut std::ffi::c_void,
) -> Result<(), String> {
    Ok(())
}

/// Cache the current Android VM/activity pointers for platform recovery helpers.
#[cfg(target_os = "android")]
pub fn init_android_runtime_context(vm_ptr: *mut std::ffi::c_void, activity_ptr: *mut std::ffi::c_void) {
    if let Ok(mut guard) = ANDROID_RUNTIME_CONTEXT.write() {
        *guard = Some(AndroidRuntimeContext {
            vm_ptr: vm_ptr as usize,
            activity_ptr: activity_ptr as usize,
        });
    }
}

/// Non-Android platforms have no Android runtime context.
#[cfg(not(target_os = "android"))]
pub fn init_android_runtime_context(_vm_ptr: *mut std::ffi::c_void, _activity_ptr: *mut std::ffi::c_void) {}

/// Open an HTTPS URL in the Android system browser.
#[cfg(target_os = "android")]
pub fn open_android_external_url(url: &str) -> Result<(), String> {
    use jni::objects::JObject;
    use jni::{jni_sig, jni_str};

    let context = android_runtime_context()?;
    let vm_ptr = context.vm_ptr as *mut jni::sys::JavaVM;
    // SAFETY: the VM and activity pointers are supplied by android-activity and
    // remain valid for the active application lifetime.
    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr) };
    let result = vm
        .attach_current_thread(|env| -> jni::errors::Result<()> {
            let activity = unsafe { JObject::from_raw(env, context.activity_ptr as jni::sys::jobject) };
            let url = env.new_string(url)?;
            env.call_method(
                &activity,
                jni_str!("openExternalUrl"),
                jni_sig!((url: java.lang.String) -> void),
                &[(&url).into()],
            )?;
            Ok(())
        })
        .map_err(|err| format!("JNI openExternalUrl failed: {err}"));
    std::mem::forget(vm);
    result
}

#[cfg(not(target_os = "android"))]
pub fn open_android_external_url(_url: &str) -> Result<(), String> {
    Err("Android external URL opener is unavailable on this platform".to_string())
}

/// Take the pending Android commercial OIDC callback, if any.
#[cfg(target_os = "android")]
pub fn take_commercial_oidc_callback() -> Option<(String, u64)> {
    PENDING_COMMERCIAL_OIDC_CALLBACK
        .write()
        .ok()
        .and_then(|mut guard| guard.take())
}

#[cfg(any(target_os = "android", test))]
fn commercial_oidc_callback_generation_matches(candidate: u64, current: u64) -> bool {
    candidate != 0 && candidate == current
}

#[cfg(target_os = "android")]
pub fn commercial_oidc_callback_generation_is_current(candidate: u64) -> bool {
    commercial_oidc_callback_generation_matches(candidate, current_activity_generation())
}

#[cfg(not(target_os = "android"))]
pub fn commercial_oidc_callback_generation_is_current(_candidate: u64) -> bool {
    false
}

#[cfg(target_os = "android")]
pub fn clear_commercial_oidc_callback() {
    if let Ok(mut guard) = PENDING_COMMERCIAL_OIDC_CALLBACK.write() {
        *guard = None;
    }
}

#[cfg(not(target_os = "android"))]
pub fn clear_commercial_oidc_callback() {}

#[cfg(not(target_os = "android"))]
pub fn take_commercial_oidc_callback() -> Option<(String, u64)> {
    None
}

/// 直接设置 Android 设备名（用于 JNI 回调或测试场景）
#[cfg(target_os = "android")]
pub fn set_android_device_name(name: String) {
    if let Ok(mut guard) = ANDROID_DEVICE_NAME.write() {
        *guard = Some(name.clone());
    }
    // 在新线程中触发回调，避免阻塞 JNI/UI 线程（回调内有文件 I/O）
    if let Some(cb) = ON_NAME_CHANGED.get() {
        let cb: &'static (dyn Fn(String) + Send + Sync) = cb.as_ref();
        std::thread::spawn(move || cb(name));
    }
}

/// 非 Android 平台的 set_android_device_name
#[cfg(not(target_os = "android"))]
pub fn set_android_device_name(name: String) {
    if let Some(cb) = ON_NAME_CHANGED.get() {
        cb(name);
    }
}

#[cfg(test)]
mod safe_area_tests {
    use super::*;

    #[test]
    fn desktop_safe_area_insets_are_observed_zero_on_host() {
        let insets = safe_area_insets();

        assert_eq!(insets.structural_top, 0.0);
        assert_eq!(insets.structural_right, 0.0);
        assert_eq!(insets.structural_bottom, 0.0);
        assert_eq!(insets.structural_left, 0.0);
        assert_eq!(insets.navigation_top, 0.0);
        assert_eq!(insets.navigation_right, 0.0);
        assert_eq!(insets.navigation_bottom, 0.0);
        assert_eq!(insets.navigation_left, 0.0);
        assert_eq!(insets.gesture_top, 0.0);
        assert_eq!(insets.gesture_right, 0.0);
        assert_eq!(insets.gesture_bottom, 0.0);
        assert_eq!(insets.gesture_left, 0.0);
        assert_eq!(insets.generation, 0);
        assert!(insets.observed);
    }

    #[test]
    fn commercial_oidc_callback_accepts_only_the_current_nonzero_activity_generation() {
        assert!(!commercial_oidc_callback_generation_matches(0, 0));
        assert!(!commercial_oidc_callback_generation_matches(3, 4));
        assert!(commercial_oidc_callback_generation_matches(4, 4));
    }

    #[test]
    fn safe_area_cache_invalidates_and_ignores_stale_callbacks() {
        let mut cache = SafeAreaInsetCache::default();

        cache.invalidate(2);

        assert_eq!(
            cache.get(),
            SafeAreaInsetPixels {
                generation: 2,
                observed: false,
                ..Default::default()
            }
        );

        assert!(!cache.set(
            1,
            InsetsPixels {
                top: 1.0,
                right: 2.0,
                bottom: 3.0,
                left: 4.0,
            },
            InsetsPixels::default(),
            InsetsPixels::default(),
            0.0,
        ));
        assert_eq!(
            cache.get(),
            SafeAreaInsetPixels {
                generation: 2,
                observed: false,
                ..Default::default()
            }
        );

        assert!(cache.set(
            2,
            InsetsPixels {
                top: 10.0,
                right: 20.0,
                bottom: 30.0,
                left: 40.0,
            },
            InsetsPixels::default(),
            InsetsPixels::default(),
            0.0,
        ));
        assert_eq!(
            cache.get(),
            SafeAreaInsetPixels {
                structural_top: 10.0,
                structural_right: 20.0,
                structural_bottom: 30.0,
                structural_left: 40.0,
                generation: 2,
                observed: true,
                ..Default::default()
            }
        );
    }

    #[test]
    fn safe_area_cache_same_values_new_generation_resets_observed_state() {
        let mut cache = SafeAreaInsetCache::default();
        assert!(cache.set(
            1,
            InsetsPixels::default(),
            InsetsPixels::default(),
            InsetsPixels::default(),
            0.0,
        ));

        cache.invalidate(2);

        assert_eq!(
            cache.get(),
            SafeAreaInsetPixels {
                generation: 2,
                observed: false,
                ..Default::default()
            }
        );

        assert!(cache.set(
            2,
            InsetsPixels::default(),
            InsetsPixels::default(),
            InsetsPixels::default(),
            0.0,
        ));
        assert_eq!(
            cache.get(),
            SafeAreaInsetPixels {
                generation: 2,
                observed: true,
                ..Default::default()
            }
        );
    }

    #[test]
    fn safe_area_cache_preserves_navigation_and_gesture_sources() {
        let mut cache = SafeAreaInsetCache::default();

        cache.invalidate(7);
        assert!(cache.set(
            7,
            InsetsPixels {
                top: 10.0,
                right: 1.0,
                bottom: 2.0,
                left: 3.0,
            },
            InsetsPixels {
                top: 0.0,
                right: 0.0,
                bottom: 48.0,
                left: 0.0,
            },
            InsetsPixels {
                top: 0.0,
                right: 8.0,
                bottom: 16.0,
                left: 8.0,
            },
            280.0,
        ));

        assert_eq!(
            cache.get(),
            SafeAreaInsetPixels {
                structural_top: 10.0,
                structural_right: 1.0,
                structural_bottom: 2.0,
                structural_left: 3.0,
                navigation_top: 0.0,
                navigation_right: 0.0,
                navigation_bottom: 48.0,
                navigation_left: 0.0,
                gesture_top: 0.0,
                gesture_right: 8.0,
                gesture_bottom: 16.0,
                gesture_left: 8.0,
                keyboard_bottom: 280.0,
                generation: 7,
                observed: true,
            }
        );
    }

    #[test]
    fn stale_callback_cannot_overwrite_navigation_source() {
        let mut cache = SafeAreaInsetCache::default();

        cache.invalidate(3);
        assert!(cache.set(
            3,
            InsetsPixels::default(),
            InsetsPixels::bottom(48.0),
            InsetsPixels::default(),
            0.0,
        ));
        cache.invalidate(4);
        assert!(!cache.set(
            3,
            InsetsPixels::default(),
            InsetsPixels::bottom(99.0),
            InsetsPixels::default(),
            0.0,
        ));

        assert_eq!(
            cache.get(),
            SafeAreaInsetPixels {
                generation: 4,
                observed: false,
                ..Default::default()
            }
        );
    }
}

// ━━ Activity Generation (Android) ━━

/// 递增 Activity 创建代数，返回新值。Java `onCreate` 调用。
#[cfg(target_os = "android")]
pub fn next_activity_generation() -> u64 {
    ACTIVITY_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}

/// 读取当前 Activity 代数。Java 权限回调用于去重。
#[cfg(target_os = "android")]
pub fn current_activity_generation() -> u64 {
    ACTIVITY_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

// ━━ Safe Area Insets ━━

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InsetsPixels {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl InsetsPixels {
    #[cfg(test)]
    fn bottom(bottom: f32) -> Self {
        Self {
            bottom,
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SafeAreaInsetPixels {
    pub structural_top: f32,
    pub structural_right: f32,
    pub structural_bottom: f32,
    pub structural_left: f32,
    pub navigation_top: f32,
    pub navigation_right: f32,
    pub navigation_bottom: f32,
    pub navigation_left: f32,
    pub gesture_top: f32,
    pub gesture_right: f32,
    pub gesture_bottom: f32,
    pub gesture_left: f32,
    pub keyboard_bottom: f32,
    pub generation: u64,
    pub observed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SafeAreaInsetCache {
    current: SafeAreaInsetPixels,
}

impl SafeAreaInsetCache {
    pub const fn new() -> Self {
        Self {
            current: SafeAreaInsetPixels {
                structural_top: 0.0,
                structural_right: 0.0,
                structural_bottom: 0.0,
                structural_left: 0.0,
                navigation_top: 0.0,
                navigation_right: 0.0,
                navigation_bottom: 0.0,
                navigation_left: 0.0,
                gesture_top: 0.0,
                gesture_right: 0.0,
                gesture_bottom: 0.0,
                gesture_left: 0.0,
                keyboard_bottom: 0.0,
                generation: 0,
                observed: false,
            },
        }
    }

    pub fn observed_zero() -> Self {
        Self {
            current: SafeAreaInsetPixels {
                observed: true,
                ..Default::default()
            },
        }
    }

    pub fn get(&self) -> SafeAreaInsetPixels {
        self.current
    }

    pub fn invalidate(&mut self, generation: u64) -> bool {
        if generation >= self.current.generation {
            self.current = SafeAreaInsetPixels {
                generation,
                observed: false,
                ..Default::default()
            };
            return true;
        }
        false
    }

    pub fn set(
        &mut self,
        generation: u64,
        structural: InsetsPixels,
        navigation: InsetsPixels,
        gesture: InsetsPixels,
        keyboard_bottom: f32,
    ) -> bool {
        if generation < self.current.generation {
            return false;
        }

        self.current = SafeAreaInsetPixels {
            structural_top: structural.top,
            structural_right: structural.right,
            structural_bottom: structural.bottom,
            structural_left: structural.left,
            navigation_top: navigation.top,
            navigation_right: navigation.right,
            navigation_bottom: navigation.bottom,
            navigation_left: navigation.left,
            gesture_top: gesture.top,
            gesture_right: gesture.right,
            gesture_bottom: gesture.bottom,
            gesture_left: gesture.left,
            keyboard_bottom,
            generation,
            observed: true,
        };
        true
    }
}

/// 获取 Safe Area Insets（物理像素）。
#[cfg(target_os = "android")]
pub fn safe_area_insets() -> SafeAreaInsetPixels {
    SAFE_AREA_INSETS.read().ok().map(|g| g.get()).unwrap_or_default()
}

/// 桌面端没有系统栏 safe area，始终返回已观测的四边 0。
#[cfg(not(target_os = "android"))]
pub fn safe_area_insets() -> SafeAreaInsetPixels {
    SafeAreaInsetCache::observed_zero().get()
}

/// 标记新窗口 generation 尚未收到 WindowInsets 首包。
#[cfg(target_os = "android")]
pub fn invalidate_safe_area_insets(generation: u64) -> bool {
    if let Ok(mut guard) = SAFE_AREA_INSETS.write() {
        return guard.invalidate(generation);
    }
    false
}

#[cfg(target_os = "android")]
pub fn set_safe_area_insets_with_sources(
    generation: u64,
    structural: InsetsPixels,
    navigation: InsetsPixels,
    gesture: InsetsPixels,
    keyboard_bottom: f32,
) -> bool {
    if let Ok(mut guard) = SAFE_AREA_INSETS.write() {
        return guard.set(generation, structural, navigation, gesture, keyboard_bottom);
    }
    false
}

// ━━ Android JNI 实现 ━━

#[cfg(target_os = "android")]
fn detect_android_device_name(
    vm_ptr: *mut std::ffi::c_void,
    activity_ptr: *mut std::ffi::c_void,
) -> Result<String, String> {
    use jni::objects::{JObject, JString};
    use jni::{jni_sig, jni_str};

    let vm_ptr = vm_ptr as *mut jni::sys::JavaVM;
    // SAFETY: vm_ptr 来自 android_app.vm_as_ptr()，保证在 app 生命周期内有效。
    // 通过 mem::forget 防止 JavaVM drop 导致 double-free。
    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr) };
    let result = vm
        .attach_current_thread(|env| {
            let activity = unsafe { JObject::from_raw(env, activity_ptr as jni::sys::jobject) };

            // 1. 尝试 BluetoothAdapter.getName()
            // 注意：Android 12+ 需要 BLUETOOTH_CONNECT 运行时权限，
            //       若未授权会抛 SecurityException。必须 exception_clear 后再继续。
            let bt_name = (|| -> jni::errors::Result<Option<String>> {
                let ctx_cls = env.find_class(jni_str!("android/content/Context"))?;
                let bt_service =
                    env.get_static_field(&ctx_cls, jni_str!("BLUETOOTH_SERVICE"), jni_sig!("Ljava/lang/String;"))?;
                let manager = env
                    .call_method(
                        &activity,
                        jni_str!("getSystemService"),
                        jni_sig!((name: java.lang.String) -> java.lang.Object),
                        &[(&bt_service.l()?).into()],
                    )?
                    .l()?;
                if manager.is_null() {
                    return Ok(None);
                }
                let adapter = env
                    .call_method(
                        &manager,
                        jni_str!("getAdapter"),
                        jni_sig!(() -> android.bluetooth.BluetoothAdapter),
                        &[],
                    )?
                    .l()?;
                if adapter.is_null() {
                    return Ok(None);
                }
                let name_obj = env
                    .call_method(&adapter, jni_str!("getName"), jni_sig!(() -> java.lang.String), &[])?
                    .l()?;
                if name_obj.is_null() {
                    return Ok(None);
                }
                let jstr = env.cast_local::<JString>(name_obj)?;
                let s = jstr.try_to_string(env)?;
                if s.is_empty() { Ok(None) } else { Ok(Some(s)) }
            })();
            match bt_name {
                Ok(Some(name)) => return Ok(name),
                Err(_) => {
                    // SecurityException 等异常会导致 JNI pending exception，
                    // 必须清除否则后续所有 JNI 调用都会失败
                    let _ = env.exception_clear();
                }
                Ok(None) => {}
            }

            // 2-4. Settings 回退链
            let resolver = env
                .call_method(
                    &activity,
                    jni_str!("getContentResolver"),
                    jni_sig!(() -> android.content.ContentResolver),
                    &[],
                )?
                .l()?;

            let read_setting = |env: &mut jni::Env,
                                class_name: &jni::strings::JNIStr,
                                key_str: &str|
             -> jni::errors::Result<Option<String>> {
                let cls = env.find_class(class_name)?;
                let key = env.new_string(key_str)?;
                let val = env
                    .call_static_method(
                        &cls,
                        jni_str!("getString"),
                        jni_sig!(
                            (resolver: android.content.ContentResolver, name: java.lang.String)
                            -> java.lang.String
                        ),
                        &[(&resolver).into(), (&key).into()],
                    )?
                    .l()?;
                if val.is_null() {
                    return Ok(None);
                }
                let jstr = env.cast_local::<JString>(val)?;
                let s = jstr.try_to_string(env)?;
                if s.is_empty() { Ok(None) } else { Ok(Some(s)) }
            };

            let candidates = [
                (jni_str!("android/provider/Settings$Global"), "device_name"),
                (jni_str!("android/provider/Settings$System"), "device_name"),
                (jni_str!("android/provider/Settings$Secure"), "bluetooth_name"),
            ];
            for (class_name, key) in &candidates {
                if let Ok(Some(name)) = read_setting(env, class_name, key) {
                    return Ok(name);
                }
            }

            // 5. Build.MODEL fallback
            let build_cls = env.find_class(jni_str!("android/os/Build"))?;
            let model_val = env.get_static_field(&build_cls, jni_str!("MODEL"), jni_sig!("Ljava/lang/String;"))?;
            let model_jstr = env.cast_local::<JString>(model_val.l()?)?;
            let name = model_jstr.try_to_string(env)?;
            Ok::<String, jni::errors::Error>(name)
        })
        .map_err(|e| format!("JNI: {e}"));
    std::mem::forget(vm);
    result
}

#[cfg(target_os = "android")]
fn android_runtime_context() -> Result<AndroidRuntimeContext, String> {
    ANDROID_RUNTIME_CONTEXT
        .read()
        .ok()
        .and_then(|guard| *guard)
        .ok_or_else(|| "Android runtime context is unavailable".to_string())
}

/// Query one setup/runtime permission status from `MainActivity`.
///
/// Return codes mirror `nativeOnSetupPermissionResult`:
/// 0 = granted/not required, 1 = denied, 2 = unavailable.
#[cfg(target_os = "android")]
pub fn query_android_setup_permission_status(kind: &str) -> Result<i32, String> {
    use jni::objects::JObject;
    use jni::{jni_sig, jni_str};

    let context = android_runtime_context()?;
    let vm_ptr = context.vm_ptr as *mut jni::sys::JavaVM;
    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr) };
    let result = vm
        .attach_current_thread(|env| -> jni::errors::Result<i32> {
            let activity = unsafe { JObject::from_raw(env, context.activity_ptr as jni::sys::jobject) };
            let kind = env.new_string(kind)?;
            env.call_method(
                &activity,
                jni_str!("querySetupPermissionStatus"),
                jni_sig!((kind: java.lang.String) -> int),
                &[(&kind).into()],
            )?
            .i()
        })
        .map_err(|err| format!("JNI querySetupPermissionStatus failed: {err}"));
    std::mem::forget(vm);
    result
}

#[cfg(not(target_os = "android"))]
pub fn query_android_setup_permission_status(_kind: &str) -> Result<i32, String> {
    Err("Android setup permission status is unavailable on this platform".to_string())
}

/// Open the platform settings page for one setup/runtime permission.
#[cfg(target_os = "android")]
pub fn open_android_setup_permission_settings(kind: &str) -> Result<(), String> {
    use jni::objects::JObject;
    use jni::{jni_sig, jni_str};

    let context = android_runtime_context()?;
    let vm_ptr = context.vm_ptr as *mut jni::sys::JavaVM;
    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr) };
    let result = vm
        .attach_current_thread(|env| -> jni::errors::Result<()> {
            let activity = unsafe { JObject::from_raw(env, context.activity_ptr as jni::sys::jobject) };
            let kind = env.new_string(kind)?;
            env.call_method(
                &activity,
                jni_str!("openSetupPermissionSettings"),
                jni_sig!((kind: java.lang.String) -> void),
                &[(&kind).into()],
            )?;
            Ok(())
        })
        .map_err(|err| format!("JNI openSetupPermissionSettings failed: {err}"));
    std::mem::forget(vm);
    result
}

#[cfg(not(target_os = "android"))]
pub fn open_android_setup_permission_settings(_kind: &str) -> Result<(), String> {
    Err("Android setup permission settings are unavailable on this platform".to_string())
}

// ━━ JNI 导出函数 ━━

/// JNI 导出：Java 端获取蓝牙权限后回调设置设备名
///
/// Java 声明: `private static native void nativeSetDeviceName(String name);`
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeSetDeviceName<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    name: jni::objects::JString<'caller>,
) {
    let _ = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let name = name.try_to_string(env)?;
        if !name.is_empty() {
            set_android_device_name(name);
        }
        Ok(())
    });
}

/// JNI 导出：Android Activity 创建时递增代数，返回新值。
///
/// Java 声明: `private static native long nativeOnActivityCreate();`
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOnActivityCreate<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
) -> jni::sys::jlong {
    next_activity_generation() as jni::sys::jlong
}

/// JNI 导出：读取当前 Activity 代数，Java 权限回调用于去重。
///
/// Java 声明: `private static native long nativeGetActivityGeneration();`
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeGetActivityGeneration<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
) -> jni::sys::jlong {
    current_activity_generation() as jni::sys::jlong
}

/// Receive an exact commercial OIDC callback URI from the active Android activity.
///
/// The URI is retained only in memory until the waiting OIDC attempt consumes it.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOnCommercialOidcCallback<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    uri: jni::objects::JString<'caller>,
    activity_generation: jni::sys::jlong,
) {
    let _ = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let uri = uri.try_to_string(env)?;
        let activity_generation = activity_generation as u64;
        if !commercial_oidc_callback_generation_is_current(activity_generation) {
            return Ok(());
        }
        if let Ok(mut guard) = PENDING_COMMERCIAL_OIDC_CALLBACK.write()
            && guard.is_none()
        {
            *guard = Some((uri, activity_generation));
        }
        Ok(())
    });
}

/// JNI 导出：Android WindowInsets listener 绑定到新 window generation。
///
/// Java 声明: `private static native void nativeOnInsetsWindowChanged(long generation);`
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOnInsetsWindowChanged<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    generation: jni::sys::jlong,
) {
    let generation = generation as u64;
    if invalidate_safe_area_insets(generation) {
        tracing::debug!(generation, "Android safe area window generation invalidated");
    } else {
        tracing::debug!(generation, "Ignored stale Android safe area window generation");
    }
}

/// JNI 导出：Android WindowInsets 变化时回调设置 Safe Area Insets
///
/// Java 声明:
/// `private static native void nativeOnInsetsChanged(long generation, int structuralTopPx, ..., int keyboardBottomPx);`
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOnInsetsChanged<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    generation: jni::sys::jlong,
    structural_top_px: jni::sys::jint,
    structural_right_px: jni::sys::jint,
    structural_bottom_px: jni::sys::jint,
    structural_left_px: jni::sys::jint,
    navigation_top_px: jni::sys::jint,
    navigation_right_px: jni::sys::jint,
    navigation_bottom_px: jni::sys::jint,
    navigation_left_px: jni::sys::jint,
    gesture_top_px: jni::sys::jint,
    gesture_right_px: jni::sys::jint,
    gesture_bottom_px: jni::sys::jint,
    gesture_left_px: jni::sys::jint,
    keyboard_bottom_px: jni::sys::jint,
) {
    let generation = generation as u64;
    let applied = set_safe_area_insets_with_sources(
        generation,
        InsetsPixels {
            top: structural_top_px as f32,
            right: structural_right_px as f32,
            bottom: structural_bottom_px as f32,
            left: structural_left_px as f32,
        },
        InsetsPixels {
            top: navigation_top_px as f32,
            right: navigation_right_px as f32,
            bottom: navigation_bottom_px as f32,
            left: navigation_left_px as f32,
        },
        InsetsPixels {
            top: gesture_top_px as f32,
            right: gesture_right_px as f32,
            bottom: gesture_bottom_px as f32,
            left: gesture_left_px as f32,
        },
        keyboard_bottom_px as f32,
    );
    if applied {
        tracing::debug!(
            generation,
            structural_top_px,
            structural_right_px,
            structural_bottom_px,
            structural_left_px,
            navigation_top_px,
            navigation_right_px,
            navigation_bottom_px,
            navigation_left_px,
            gesture_top_px,
            gesture_right_px,
            gesture_bottom_px,
            gesture_left_px,
            "Android safe area insets updated"
        );
    } else {
        tracing::debug!(
            generation,
            structural_top_px,
            structural_right_px,
            structural_bottom_px,
            structural_left_px,
            navigation_top_px,
            navigation_right_px,
            navigation_bottom_px,
            navigation_left_px,
            gesture_top_px,
            gesture_right_px,
            gesture_bottom_px,
            gesture_left_px,
            "Ignored stale Android safe area insets"
        );
    }
}

// ━━ Setup Permission JNI Bridge ━━

/// Pending setup permission result, written by JNI, read by frontend Bevy system.
///
/// Stored as (request_id, result_code, generation) tuple.
/// `request_id`: "notifications" | "local_network" | "device_name_suggestion"
/// `result_code`: 0 = granted, 1 = denied, 2 = unavailable
#[cfg(target_os = "android")]
static PENDING_SETUP_PERMISSION_RESULT: RwLock<Option<(String, i32, u64)>> = RwLock::new(None);

/// Pending device name suggestion from setup, written by JNI.
#[cfg(target_os = "android")]
static PENDING_SETUP_DEVICE_NAME_SUGGESTION: RwLock<Option<(String, u64)>> = RwLock::new(None);

/// Take the pending setup permission result, if any.
#[cfg(target_os = "android")]
pub fn take_setup_permission_result() -> Option<(String, i32, u64)> {
    PENDING_SETUP_PERMISSION_RESULT.write().ok().and_then(|mut g| g.take())
}

/// Take the pending setup device name suggestion, if any.
#[cfg(target_os = "android")]
pub fn take_setup_device_name_suggestion() -> Option<(String, u64)> {
    PENDING_SETUP_DEVICE_NAME_SUGGESTION
        .write()
        .ok()
        .and_then(|mut g| g.take())
}

/// JNI 导出：setup 权限结果回调
///
/// Java 声明:
/// `private static native void nativeOnSetupPermissionResult(
///     String requestId, int resultCode, long activityGeneration);`
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOnSetupPermissionResult<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    request_id: jni::objects::JString<'caller>,
    result_code: jni::sys::jint,
    activity_generation: jni::sys::jlong,
) {
    let _ = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let id = request_id.try_to_string(env)?;
        if let Ok(mut guard) = PENDING_SETUP_PERMISSION_RESULT.write() {
            *guard = Some((id, result_code, activity_generation as u64));
        }
        Ok(())
    });
}

/// JNI 导出：setup 设备名建议回调
///
/// Java 声明:
/// `private static native void nativeOnSetupDeviceNameSuggestion(
///     String deviceName, long activityGeneration);`
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOnSetupDeviceNameSuggestion<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    device_name: jni::objects::JString<'caller>,
    activity_generation: jni::sys::jlong,
) {
    let _ = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let name = device_name.try_to_string(env)?;
        if !name.is_empty() {
            if let Ok(mut guard) = PENDING_SETUP_DEVICE_NAME_SUGGESTION.write() {
                *guard = Some((name, activity_generation as u64));
            }
        }
        Ok(())
    });
}
