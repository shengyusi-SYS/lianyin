use anyhow::Context;
use bevy::ecs::system::Res;
use jni::{jni_sig, jni_str, objects::JObject, vm::JavaVM};
use lianyin_share::structs::invoke::InvokeSenderTrait;

use crate::{ResourceClientCtx, plugin::haptic};

use super::cache::{DEVICE_CHANGE_TX, INVOKE_SENDER, MEDIA_HELPER_CLASS, TOKIO_RT};

pub(super) fn init_android_media() {
    let result: anyhow::Result<()> = (|| {
        let android_app = bevy::android::ANDROID_APP.get().context("no android app")?;
        let vm = unsafe { JavaVM::from_raw(android_app.vm_as_ptr() as *mut _) };

        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let activity = unsafe { JObject::from_raw(env, android_app.activity_as_ptr() as jni::sys::jobject) };
            let activity_class = env.get_object_class(&activity)?;
            let loader = activity_class.get_class_loader(env)?;

            let helper_class_name = env.new_string("fun.eztools.lianyin.MediaHelper")?;
            let helper_class = loader.load_class(env, &helper_class_name)?;
            let helper_global = env.new_global_ref(helper_class)?;
            let _ = MEDIA_HELPER_CLASS.set(helper_global);

            let Some(cached_helper_class) = MEDIA_HELPER_CLASS.get() else {
                tracing::error!("android_media: MediaHelper class cache unavailable");
                return Ok(());
            };

            env.call_static_method(
                cached_helper_class,
                jni_str!("init"),
                jni_sig!((context: android.content.Context) -> void),
                &[(&activity).into()],
            )?;

            let volume_class_name = env.new_string("fun.eztools.lianyin.VolumeHelper")?;
            let volume_class = loader.load_class(env, &volume_class_name)?;
            let volume_global = env.new_global_ref(volume_class)?;

            env.call_static_method(
                &volume_global,
                jni_str!("init"),
                jni_sig!((context: android.content.Context) -> void),
                &[(&activity).into()],
            )?;

            lianyin_media::system_volume::android::init_jni(android_app.vm_as_ptr() as *mut _, volume_global);

            let haptic_class_name = env.new_string("fun.eztools.lianyin.HapticHelper")?;
            let haptic_class = loader.load_class(env, &haptic_class_name)?;
            let haptic_global = env.new_global_ref(haptic_class)?;
            env.call_static_method(
                &haptic_global,
                jni_str!("init"),
                jni_sig!((context: android.content.Context) -> void),
                &[(&activity).into()],
            )?;
            haptic::init_haptic_class(haptic_global);

            Ok(())
        })?;

        Ok(())
    })();

    if let Err(e) = result {
        tracing::error!(error = %e, "JNI init_android_media failed");
    }
}

pub(super) fn init_media_statics(ctx: Res<ResourceClientCtx>) {
    let _ = INVOKE_SENDER.set(ctx.invoke_sender.ivk_tx.downgrade());
    let _ = TOKIO_RT.set(ctx.rt.clone());

    {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let _ = DEVICE_CHANGE_TX.set(tx);

        let weak_invoke = ctx.invoke_sender.ivk_tx.downgrade();
        ctx.rt.spawn(async move {
            let mut pending = false;
            loop {
                if pending {
                    match tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv()).await {
                        Ok(Some(())) => continue,
                        Ok(None) => break,
                        Err(_) => {
                            pending = false;
                            let Some(ivk_tx) = weak_invoke.upgrade() else {
                                break;
                            };
                            let ivk_debounce = crate::invoke_sender::InvokeSender { ivk_tx };
                            tracing::info!("android_media: debounced device change, refreshing devices");
                            if let Err(e) = crate::plugin::android_audio_events::dispatch_audio_output_event(
                                &ivk_debounce,
                                crate::plugin::android_audio_events::AndroidAudioOutputEvent::TopologyChanged,
                            )
                            .await
                            {
                                tracing::error!(error = %e, "android_media: refresh_devices failed");
                            }
                        }
                    }
                } else {
                    match rx.recv().await {
                        Some(()) => pending = true,
                        None => break,
                    }
                }
            }
            tracing::debug!("android_media: device change debounce task exited");
        });
    }

    let ivk = ctx.invoke_sender.clone();
    ctx.rt.spawn(async move {
        match ivk.get_control_authority_snapshot().await {
            Ok(snapshot) => super::state_sync::sync_control_authority_background(&snapshot),
            Err(e) => {
                tracing::warn!(error = %e, "android_media: failed to init ACTIVE_ZONE_ID from authority");
            }
        }
    });
}

pub fn dismiss_splash() {
    let result: anyhow::Result<()> = (|| {
        let android_app = bevy::android::ANDROID_APP.get().context("no android app")?;
        let vm = unsafe { JavaVM::from_raw(android_app.vm_as_ptr() as *mut _) };

        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let activity = unsafe { JObject::from_raw(env, android_app.activity_as_ptr() as jni::sys::jobject) };
            let activity_class = env.get_object_class(&activity)?;
            env.call_static_method(
                &activity_class,
                jni_str!("notifySplashReady"),
                jni_sig!(() -> void),
                &[],
            )?;
            Ok(())
        })?;

        Ok(())
    })();

    if let Err(e) = result {
        tracing::error!(error = %e, "JNI dismiss_splash failed");
    }
}
