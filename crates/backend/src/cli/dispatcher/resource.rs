//! Saved audio inputs in the Resource Library.
use super::{backend_error, invalid_argument, to_value, zone};
use crate::cli::{
    contract::{CliError, ResourceCommand},
    invoke_client::InvokeClient,
};
use lianyin_share::{
    EndpointId,
    structs::invoke::{
        DeleteAudioSourceInvoke, InvokeSenderTrait, ListPeerAudioSourcesInvoke, SaveAudioSourceInvoke,
        SetAudioSourcePublishedInvoke,
    },
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn source_id(
    client: &InvokeClient,
    selector: &str,
    from: Option<EndpointId>,
) -> Result<Uuid, CliError> {
    if let Ok(id) = Uuid::parse_str(selector) {
        return Ok(id);
    }
    let ids: Vec<_> = match from {
        Some(peer) => client
            .list_peer_audio_sources(ListPeerAudioSourcesInvoke {
                endpoint_id: peer.to_string(),
            })
            .await
            .map_err(backend_error)?
            .into_iter()
            .filter(|s| s.name == selector)
            .map(|s| s.id)
            .collect(),
        None => client
            .list_audio_sources()
            .await
            .map_err(backend_error)?
            .into_iter()
            .filter(|s| s.name == selector)
            .map(|s| s.id)
            .collect(),
    };
    match ids.as_slice() {
        [id] => Ok(*id),
        [] => Err(invalid_argument("Audio source not found.")),
        _ => Err(invalid_argument(
            "Several sources have this name. Choose an ID from resource list.",
        )),
    }
}

pub(super) async fn dispatch(client: &InvokeClient, command: ResourceCommand) -> Result<Value, CliError> {
    match command {
        ResourceCommand::List { from: Some(peer) } => to_value(
            client
                .list_peer_audio_sources(ListPeerAudioSourcesInvoke {
                    endpoint_id: peer.to_string(),
                })
                .await
                .map_err(backend_error)?,
        ),
        ResourceCommand::List { from: None } => to_value(client.list_audio_sources().await.map_err(backend_error)?),
        ResourceCommand::Add {
            name,
            location,
            zone: selector,
        } => {
            let default_zone_id = match selector {
                Some(zone) => Some(zone::target_id(client, Some(&zone)).await?),
                None => None,
            };
            to_value(
                client
                    .save_audio_source(SaveAudioSourceInvoke {
                        id: None,
                        name,
                        location,
                        default_zone_id,
                    })
                    .await
                    .map_err(backend_error)?,
            )
        }
        ResourceCommand::Share { resource, published } => {
            let id = source_id(client, &resource, None).await?;
            client
                .set_audio_source_published(SetAudioSourcePublishedInvoke { id, published })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "id": id, "published": published }))
        }
        ResourceCommand::Remove { resource } => {
            let id = source_id(client, &resource, None).await?;
            client
                .delete_audio_source(DeleteAudioSourceInvoke { id })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "id": id }))
        }
    }
}
