//! 触觉反馈：移动平台使用系统反馈，桌面保留空实现。

#[cfg(target_os = "android")]
mod android_impl {
    use anyhow::Context;
    use jni::{
        jni_sig, jni_str,
        objects::{Global, JClass},
        vm::JavaVM,
    };
    use std::sync::OnceLock;

    static HAPTIC_HELPER_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();

    /// 缓存已加载的 HapticHelper class（由 init_android_media 调用）
    pub fn init(cls: Global<JClass<'static>>) {
        HAPTIC_HELPER_CLASS.set(cls).ok();
        tracing::info!("HapticHelper JNI initialized");
    }

    pub fn trigger_click() {
        let result: anyhow::Result<()> = (|| {
            let cls = HAPTIC_HELPER_CLASS.get().context("HapticHelper class not cached")?;
            let android_app = bevy::android::ANDROID_APP.get().context("no android app")?;
            let vm = unsafe { JavaVM::from_raw(android_app.vm_as_ptr() as *mut _) };
            vm.attach_current_thread(|env| -> jni::errors::Result<()> {
                env.call_static_method(cls, jni_str!("performClick"), jni_sig!(() -> void), &[])?;
                Ok(())
            })?;
            Ok(())
        })();
        if let Err(e) = result {
            tracing::warn!(error = %e, "haptic trigger_click failed");
        }
    }
}

/// 移动端切歌和底栏切页共用系统轻触反馈。
pub fn trigger_haptic_click() {
    #[cfg(target_os = "android")]
    android_impl::trigger_click();
    #[cfg(target_os = "ios")]
    ios_impl::trigger_click();
}

#[cfg(target_os = "ios")]
mod ios_impl {
    use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
    use objc2_ui_kit::{UIImpactFeedbackGenerator, UIImpactFeedbackStyle};
    use std::cell::RefCell;

    thread_local! {
        static GENERATOR: RefCell<Option<Retained<UIImpactFeedbackGenerator>>> = const { RefCell::new(None) };
    }

    pub(super) fn trigger_click() {
        dispatch2::DispatchQueue::main().exec_async(|| {
            let Some(main) = MainThreadMarker::new() else {
                return;
            };
            GENERATOR.with_borrow_mut(|generator| {
                let generator = generator.get_or_insert_with(|| {
                    // initWithStyle supports the iOS 16 baseline; the replacement
                    // view-bound initializer requires a newer system.
                    #[allow(deprecated)]
                    UIImpactFeedbackGenerator::initWithStyle(
                        UIImpactFeedbackGenerator::alloc(main),
                        UIImpactFeedbackStyle::Light,
                    )
                });
                generator.impactOccurred();
                generator.prepare();
            });
        });
    }
}

/// 缓存 HapticHelper class（仅 Android）
#[cfg(target_os = "android")]
pub fn init_haptic_class(cls: jni::objects::Global<jni::objects::JClass<'static>>) {
    android_impl::init(cls);
}
