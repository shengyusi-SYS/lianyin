//! Narrow management actions. Return writes directly so an unrelated read
//! cannot turn a committed operation into an apparent failure.
use super::{CliError, InvokeClient, backend_error, invalid_argument, to_value};
use crate::cli::contract::{NetworkCommand, StorageCommand};
use lianyin_share::structs::invoke::{
    InvokeSenderTrait, SetAudioRetentionInvoke, SetAuxiliaryPreferenceInvoke, SetNetworkPreferencesInvoke,
};
use lianyin_share::structs::settings::AudioRetention;
use serde_json::{Value, json};

pub(super) async fn network(client: &InvokeClient, command: NetworkCommand) -> Result<Value, CliError> {
    match command {
        NetworkCommand::Status => {
            let mut data = to_value(client.get_network_services_status().await.map_err(backend_error)?)?;
            data["relay"] = to_value(client.get_iroh_relay_status().await.map_err(backend_error)?)?;
            Ok(data)
        }
        NetworkCommand::Set(update) => {
            if update == SetNetworkPreferencesInvoke::default() {
                return Err(invalid_argument("select at least one network preference"));
            }
            to_value(client.set_network_preferences(update).await.map_err(backend_error)?)
        }
    }
}

pub(super) async fn storage(client: &InvokeClient, command: StorageCommand) -> Result<Value, CliError> {
    match command {
        StorageCommand::Status => {
            let stats = client.get_db_stats().await.map_err(backend_error)?;
            let settings = client.get_backend_settings().await.map_err(backend_error)?;
            // Exclude cleanup_libraries; that unbounded list belongs to library list.
            Ok(json!({
                "music_count":stats.music_count, "library_count":stats.library_count, "playlist_count":stats.music_list_count,
                "audio_cache":stats.audio_cache,"main_library_audio":stats.main_library_audio,
                "cover_cache_size_bytes":stats.cover_cache_size_bytes,"solidify":stats.audio_retention == AudioRetention::Save,
                "audio_retention":stats.audio_retention, "main_shared":stats.main_shared,
                "automatic_fetch":settings.automatic_auxiliary_fetch, "retain_covers":settings.retain_referenced_covers,
            }))
        }
        StorageCommand::Set {
            automatic_fetch,
            retain_covers,
        } => {
            if automatic_fetch.is_none() && retain_covers.is_none() {
                return Err(invalid_argument("select at least one storage preference"));
            }
            let settings = client
                .set_auxiliary_preference(SetAuxiliaryPreferenceInvoke {
                    automatic_fetch,
                    retain_referenced_covers: retain_covers,
                })
                .await
                .map_err(backend_error)?;
            Ok(
                json!({"automatic_fetch":settings.automatic_auxiliary_fetch,"retain_covers":settings.retain_referenced_covers}),
            )
        }
        StorageCommand::Retention { retention } => set_retention(client, retention).await,
        StorageCommand::Solidify { enabled } => set_retention(client, AudioRetention::from_solidify(enabled)).await,
        StorageCommand::ClearAudio => to_value(client.clear_audio_cache().await.map_err(backend_error)?),
        StorageCommand::ClearCovers => {
            Ok(json!({"deleted_files":client.clear_cover_cache().await.map_err(backend_error)?}))
        }
    }
}

async fn set_retention(client: &InvokeClient, retention: AudioRetention) -> Result<Value, CliError> {
    let saved = client
        .set_audio_retention(SetAudioRetentionInvoke { retention })
        .await
        .map_err(backend_error)?;
    Ok(json!({
        "audio_retention": saved.effective(),
        "main_shared": saved.main_shared,
        "solidify": saved.effective() == AudioRetention::Save,
    }))
}
