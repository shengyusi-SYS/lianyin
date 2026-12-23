use lianyin_share::structs::invoke::{PlaybackAuthorityGuard, SystemMediaTransportCommand};

use super::cache::{DEVICE_CHANGE_TX, TOKIO_RT, accepted_authority_state, active_invoke_sender};
use crate::plugin::system_media::android::{
    map_jni_command, resolve_android_authority_guard_for_media_command, should_drop_jni_command_for_generation,
};
use crate::plugin::system_media::{DispatchOutcome, dispatch_guarded_system_media_command};

async fn dispatch_media_command(
    ivk: crate::invoke_sender::InvokeSender,
    command: jni::sys::jint,
    guard: PlaybackAuthorityGuard,
    media_command: SystemMediaTransportCommand,
) {
    let zone_id = guard.target.zone_id.clone();
    match dispatch_guarded_system_media_command(&ivk, uuid::Uuid::now_v7(), guard, media_command).await {
        Ok(DispatchOutcome::Sent { mapped_action }) => {
            tracing::debug!(source_command = command, mapped_action, %zone_id, "android_media: mapped JNI command");
        }
        Ok(DispatchOutcome::Dropped { mapped_action, reason }) => {
            tracing::debug!(source_command = command, mapped_action, %zone_id, %reason, "android_media: dropped JNI command");
        }
        Err(error) => {
            tracing::error!(source_command = command, %zone_id, %error, "android_media: media command failed");
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MediaHelper_nativeOnMediaCommand(
    _env: jni::sys::JNIEnv,
    _class: jni::sys::jobject,
    command: jni::sys::jint,
    extra_long: jni::sys::jlong,
    authority_revision: jni::sys::jlong,
    publish_generation: jni::sys::jlong,
) {
    let Some(ivk) = active_invoke_sender() else {
        tracing::debug!(command, "android_media: JNI command without active frontend");
        return;
    };
    let Some(rt) = TOKIO_RT.get() else {
        tracing::warn!(command, "android_media: JNI cmd but TOKIO_RT not set");
        return;
    };

    let accepted = accepted_authority_state();
    if should_drop_jni_command_for_generation(&accepted.publish_token, authority_revision, publish_generation) {
        return;
    }
    let Some(mut media_command) = map_jni_command(command, extra_long) else {
        return;
    };
    if let SystemMediaTransportCommand::SeekTo { entry, .. } = &mut media_command {
        if !accepted.capabilities.seek
            || super::cache::with_cache(|cache| {
                cache.publish_token == accepted.publish_token
                    && cache.playback_source.as_ref().is_some_and(|source| !source.can_seek)
            })
        {
            return;
        }
        *entry = accepted.entry.clone();
    }
    let Ok(Some(guard)) = resolve_android_authority_guard_for_media_command(&accepted, &media_command) else {
        return;
    };
    let ticket = crate::invoke_sender::reserve_playback_request();
    rt.spawn(crate::invoke_sender::ordered_playback(ticket, async move {
        if should_drop_jni_command_for_generation(
            &accepted_authority_state().publish_token,
            authority_revision,
            publish_generation,
        ) {
            return;
        }
        dispatch_media_command(ivk, command, guard, media_command).await;
    }));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MediaHelper_nativeOnAudioDeviceChanged(
    _env: jni::sys::JNIEnv,
    _class: jni::sys::jobject,
) {
    tracing::info!("android_media: audio device changed callback");
    if let Some(tx) = DEVICE_CHANGE_TX.get() {
        let _ = tx.send(());
    } else {
        tracing::warn!("android_media: device change but DEVICE_CHANGE_TX not set");
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MediaHelper_nativeOnAudioOutputBecomingNoisy(
    _env: jni::sys::JNIEnv,
    _class: jni::sys::jobject,
) {
    let (Some(sender), Some(runtime)) = (active_invoke_sender(), TOKIO_RT.get()) else {
        tracing::debug!("android_media: NOISY without active frontend");
        return;
    };
    runtime.spawn(async move {
        if let Err(error) = crate::plugin::android_audio_events::dispatch_audio_output_event(
            &sender,
            crate::plugin::android_audio_events::AndroidAudioOutputEvent::BecomingNoisy,
        )
        .await
        {
            tracing::error!(%error, "android_media: local NOISY fact failed");
        }
    });
}
