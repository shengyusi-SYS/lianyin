use lianyin_share::structs::invoke::{
    FavoriteRemoteLibraryInvoke, GetRemoteLibraryInvoke, GetRemoteSharedLibrariesInvoke, InvokeSenderTrait,
    ParentFilter, RemoteBrowseReadFailure, RemoteBrowseSourceResult, UnfavoriteLibraryInvoke,
};
use lianyin_share::structs::library::Library;
use serde::Serialize;
use serde_json::{Value, json};

use super::{backend_error, invalid_argument, page::collection_page, to_value, validate_page};
use crate::cli::{
    contract::{CliError, SubscriptionCommand},
    invoke_client::InvokeClient,
};

#[cfg(test)]
mod tests;

#[derive(Serialize)]
struct RootEntry<'a> {
    endpoint_id: &'a str,
    display_name: &'a str,
    #[serde(flatten)]
    content: RootContent<'a>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum RootContent<'a> {
    Library { library: &'a Library },
    Empty,
    Failed { error: RemoteBrowseReadFailure },
}

fn root_entry<'a>(source: &'a RemoteBrowseSourceResult<Library>, content: RootContent<'a>) -> (String, RootEntry<'a>) {
    let library_id = match &content {
        RootContent::Library { library } => Some(library.meta.id.as_str()),
        RootContent::Empty | RootContent::Failed { .. } => None,
    };
    // JSON tuple encoding separates peer/library identity from an empty or failed
    // peer, including when different peers publish the same library ID.
    let key = json!([source.endpoint_id, library_id]).to_string();
    (
        key,
        RootEntry {
            endpoint_id: &source.endpoint_id,
            display_name: &source.display_name,
            content,
        },
    )
}

pub(super) async fn dispatch(
    client: &InvokeClient,
    command: SubscriptionCommand,
    request_id: &str,
) -> Result<Value, CliError> {
    match command {
        SubscriptionCommand::Browse {
            endpoint_id,
            parent_id: Some(parent_id),
            page,
        } => {
            validate_page(page.limit)?;
            let endpoint_id = endpoint_id.ok_or_else(|| invalid_argument("browsing children requires endpoint-id"))?;
            let sources = client
                .get_remote_library(GetRemoteLibraryInvoke {
                    endpoint_id: Some(endpoint_id.clone()),
                    ids: None,
                    parent_filter: ParentFilter::ChildOf(parent_id.clone()),
                })
                .await
                .map_err(backend_error)?;
            // The exact read returns the target, including when its directory is empty.
            let (_, items) = sources.into_iter().find(|(id, _)| id == &endpoint_id).ok_or_else(|| {
                backend_error("remote library read did not complete; check node connectivity and access")
            })?;
            collection_page(
                items.into_iter().map(|item| (item.meta.id.clone(), item)),
                page,
                request_id,
                "items",
                json!({ "endpoint_id": endpoint_id, "parent_id": parent_id }),
            )
        }
        SubscriptionCommand::Browse {
            endpoint_id,
            parent_id: None,
            page,
        } => {
            validate_page(page.limit)?;
            let sources = client
                .get_remote_shared_libraries(GetRemoteSharedLibrariesInvoke {
                    endpoint_id: endpoint_id.clone(),
                })
                .await
                .map_err(backend_error)?;
            let failures = sources.iter().filter(|source| source.items.is_err()).count();
            if failures != 0 && failures == sources.len() {
                return Err(backend_error(
                    "no remote library read succeeded; check node connectivity and access",
                ));
            }
            let mut entries = Vec::new();
            for source in &sources {
                match &source.items {
                    Ok(libraries) if libraries.is_empty() => entries.push(root_entry(source, RootContent::Empty)),
                    Ok(libraries) => entries.extend(
                        libraries
                            .iter()
                            .map(|library| root_entry(source, RootContent::Library { library })),
                    ),
                    Err(error) => entries.push(root_entry(source, RootContent::Failed { error: *error })),
                }
            }
            collection_page(
                entries,
                page,
                request_id,
                "items",
                json!({ "endpoint_id": endpoint_id, "parent_id": null, "partial": failures != 0 }),
            )
        }
        SubscriptionCommand::Add {
            endpoint_id,
            library_id,
        } => to_value(
            client
                .favorite_remote_library(FavoriteRemoteLibraryInvoke {
                    endpoint_id,
                    library_id,
                })
                .await
                .map_err(backend_error)?,
        ),
        SubscriptionCommand::Remove { library_id } => {
            client
                .unfavorite_library(UnfavoriteLibraryInvoke {
                    library_id: library_id.clone(),
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "library_id": library_id, "removed": true }))
        }
    }
}
