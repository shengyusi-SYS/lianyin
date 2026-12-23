use anyhow::Context;
use jni::{
    jni_sig, jni_str,
    objects::{JByteArray, JObject},
    vm::JavaVM,
};

use crate::plugin::system_media::projection::NotificationSnapshot;
use crate::plugin::system_media::publish_token::PublishToken;

use super::cache::{MEDIA_HELPER_CLASS, active_publish_token};

pub(super) fn get_java_vm() -> anyhow::Result<JavaVM> {
    let android_app = bevy::android::ANDROID_APP.get().context("no android app")?;
    Ok(unsafe { JavaVM::from_raw(android_app.vm_as_ptr() as *mut _) })
}

fn snapshot_matches_publish_generation(snapshot: &NotificationSnapshot, publish_token: &PublishToken) -> bool {
    snapshot.publish_authority_revision == publish_token.authority_revision
        && snapshot.publish_generation == publish_token.publish_generation
}

pub(super) fn apply_notification_snapshot(snapshot: &NotificationSnapshot) {
    let publish_token = active_publish_token();
    if !snapshot_matches_publish_generation(snapshot, &publish_token) {
        tracing::warn!(
            snapshot_authority_revision = snapshot.publish_authority_revision,
            snapshot_publish_generation = snapshot.publish_generation,
            current_authority_revision = publish_token.authority_revision,
            current_publish_generation = publish_token.publish_generation,
            "android_media: drop notification snapshot because publish generation is stale"
        );
        return;
    }

    let result: anyhow::Result<()> = (|| {
        let cls = MEDIA_HELPER_CLASS.get().context("MediaHelper class not cached")?;
        let vm = get_java_vm()?;
        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let j_title: JObject = match snapshot.title.as_deref() {
                Some(value) => env.new_string(value)?.into(),
                None => JObject::null(),
            };
            let j_artist: JObject = match snapshot.artist.as_deref() {
                Some(value) => env.new_string(value)?.into(),
                None => JObject::null(),
            };
            let j_album: JObject = match snapshot.album.as_deref() {
                Some(value) => env.new_string(value)?.into(),
                None => JObject::null(),
            };
            let j_artwork: JObject = match snapshot.artwork_bytes.as_ref() {
                Some(bytes) => JByteArray::from(env.byte_array_from_slice(bytes)?).into(),
                None => JObject::null(),
            };

            env.call_static_method(
                cls,
                jni_str!("applyNotificationSnapshot"),
                jni_sig!(
                    (
                        dirty_mask: int,
                        version: long,
                        media_identity_version: long,
                        publish_authority_revision: long,
                        publish_generation: long,
                        command_bits: int,
                        is_playing: boolean,
                        waiting_for_playback: boolean,
                        can_seek: boolean,
                        position_ms: long,
                        duration_ms: long,
                        title: java.lang.String,
                        artist: java.lang.String,
                        album: java.lang.String,
                        artwork_bytes: byte[]
                    ) -> void
                ),
                &[
                    (snapshot.dirty as i32).into(),
                    (snapshot.version as i64).into(),
                    (snapshot.media_identity_version as i64).into(),
                    (snapshot.publish_authority_revision as i64).into(),
                    (snapshot.publish_generation as i64).into(),
                    (snapshot.capabilities.command_bits() as i32).into(),
                    snapshot.is_playing.unwrap_or(false).into(),
                    snapshot.waiting_for_playback.into(),
                    snapshot.can_seek.into(),
                    (snapshot.position_ms.unwrap_or(0) as i64).into(),
                    (snapshot.duration_ms.unwrap_or(0) as i64).into(),
                    (&j_title).into(),
                    (&j_artist).into(),
                    (&j_album).into(),
                    (&j_artwork).into(),
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    })();

    if let Err(e) = result {
        tracing::error!(error = %e, "JNI apply_notification_snapshot failed");
    }
}

#[cfg(test)]
mod tests {
    use super::snapshot_matches_publish_generation;
    use crate::plugin::system_media::projection::NotificationSnapshot;
    use crate::plugin::system_media::publish_token::PublishToken;

    fn snapshot(authority_revision: u64, publish_generation: u64) -> NotificationSnapshot {
        NotificationSnapshot {
            dirty: 0,
            version: 0,
            media_identity_version: 0,
            publish_authority_revision: authority_revision,
            publish_generation,
            capabilities: Default::default(),
            is_playing: None,
            waiting_for_playback: false,
            can_seek: true,
            position_ms: None,
            duration_ms: None,
            title: None,
            artist: None,
            album: None,
            artwork_bytes: None,
        }
    }

    #[test]
    fn android_notification_snapshot_apply_gate_rejects_stale_publish_generation() {
        let current = PublishToken::new(3, 5, Some("zone-b".to_string()));

        assert!(snapshot_matches_publish_generation(&snapshot(3, 5), &current));
        assert!(!snapshot_matches_publish_generation(&snapshot(2, 5), &current));
        assert!(!snapshot_matches_publish_generation(&snapshot(3, 4), &current));
    }
}
