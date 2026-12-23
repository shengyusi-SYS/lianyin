use super::VolumeControl;
use anyhow::{Context, Result};
use jni::{
    jni_sig, jni_str,
    objects::{Global, JClass},
    vm::JavaVM,
};
use std::sync::OnceLock;

/// 线程安全的 JavaVM 指针包装
struct JavaVmPtr(*mut jni::sys::JavaVM);

// SAFETY: JavaVM 指针在 JNI 规范中是线程安全的，可在任意线程上 AttachCurrentThread
unsafe impl Send for JavaVmPtr {}
unsafe impl Sync for JavaVmPtr {}

/// 缓存 JavaVM 指针（由 frontend 初始化时设置）
static JAVA_VM_PTR: OnceLock<JavaVmPtr> = OnceLock::new();

/// 缓存 VolumeHelper 的 JClass global ref
static VOLUME_HELPER_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();

/// 由 frontend 在 JNI 初始化阶段调用，传入 JavaVM 指针和通过正确 classloader 加载的 VolumeHelper class。
///
/// # Safety
/// `vm_ptr` 必须是有效的 `JavaVM*` 指针（来自 `android_app.vm_as_ptr()`）。
pub fn init_jni(vm_ptr: *mut jni::sys::JavaVM, volume_helper_class: Global<JClass<'static>>) {
    JAVA_VM_PTR.set(JavaVmPtr(vm_ptr)).ok();
    VOLUME_HELPER_CLASS.set(volume_helper_class).ok();
    tracing::info!("Android volume control JNI initialized");
}

fn get_java_vm() -> Result<JavaVM> {
    let wrapper = JAVA_VM_PTR.get().context("JavaVM not initialized for volume control")?;
    Ok(unsafe { JavaVM::from_raw(wrapper.0 as *mut _) })
}

fn is_jni_ready() -> bool {
    JAVA_VM_PTR.get().is_some() && VOLUME_HELPER_CLASS.get().is_some()
}

pub struct AndroidVolumeController {
    device_id: String,
}

impl AndroidVolumeController {
    pub fn new(cpal_device_id: &str) -> Result<Self> {
        Ok(Self {
            device_id: cpal_device_id.to_string(),
        })
    }
}

impl VolumeControl for AndroidVolumeController {
    fn get_master_volume(&self) -> Result<f32> {
        if !is_jni_ready() {
            return Ok(1.0);
        }
        let cls = VOLUME_HELPER_CLASS.get().context("VolumeHelper class not cached")?;
        let vm = get_java_vm()?;
        let volume = vm.attach_current_thread(|env| -> jni::errors::Result<f32> {
            let result = env.call_static_method(cls, jni_str!("getMasterVolume"), jni_sig!(() -> float), &[])?;
            Ok(result.f()?)
        })?;
        Ok(volume)
    }

    fn set_master_volume(&self, level: f32) -> Result<()> {
        if !is_jni_ready() {
            return Ok(());
        }
        let cls = VOLUME_HELPER_CLASS.get().context("VolumeHelper class not cached")?;
        let vm = get_java_vm()?;
        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            env.call_static_method(
                cls,
                jni_str!("setMasterVolume"),
                jni_sig!((level: float) -> void),
                &[level.into()],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn is_muted(&self) -> Result<bool> {
        if !is_jni_ready() {
            return Ok(false);
        }
        let cls = VOLUME_HELPER_CLASS.get().context("VolumeHelper class not cached")?;
        let vm = get_java_vm()?;
        let muted = vm.attach_current_thread(|env| -> jni::errors::Result<bool> {
            let result = env.call_static_method(cls, jni_str!("isMuted"), jni_sig!(() -> boolean), &[])?;
            Ok(result.z()?)
        })?;
        Ok(muted)
    }

    fn set_mute(&self, mute: bool) -> Result<()> {
        if !is_jni_ready() {
            return Ok(());
        }
        let cls = VOLUME_HELPER_CLASS.get().context("VolumeHelper class not cached")?;
        let vm = get_java_vm()?;
        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            env.call_static_method(
                cls,
                jni_str!("setMute"),
                jni_sig!((mute: boolean) -> void),
                &[mute.into()],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn device_id(&self) -> &str {
        &self.device_id
    }

    fn native_device_id(&self) -> &str {
        "default"
    }
}
