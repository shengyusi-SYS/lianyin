use lianyin_share::structs::invoke::{
    BrowseExternalSourceInvoke, CheckExternalSourceInvoke, InvokeSenderTrait, RemoveExternalSourceInvoke,
    SaveExternalSourceInvoke,
};
use serde_json::{Value, json};

use super::{backend_error, page::collection_page, to_value, validate_page};
use crate::cli::{
    contract::{CliError, SourceCommand},
    invoke_client::InvokeClient,
};

pub(super) async fn dispatch(
    client: &InvokeClient,
    command: SourceCommand,
    request_id: &str,
) -> Result<Value, CliError> {
    match command {
        SourceCommand::List(page) => {
            validate_page(page.limit)?;
            let items = client.get_external_sources().await.map_err(backend_error)?;
            collection_page(
                items.into_iter().map(|item| (item.id.clone(), item)),
                page,
                request_id,
                "items",
                json!({}),
            )
        }
        SourceCommand::Check { connection } => to_value(
            client
                .check_external_source(CheckExternalSourceInvoke { connection })
                .await
                .map_err(backend_error)?,
        ),
        SourceCommand::Add { name, connection } => to_value(
            client
                .save_external_source(SaveExternalSourceInvoke { name, connection })
                .await
                .map_err(backend_error)?,
        ),
        SourceCommand::Browse { source_id, path, page } => {
            validate_page(page.limit)?;
            let result = client
                .browse_external_source(BrowseExternalSourceInvoke {
                    source_id: source_id.clone(),
                    path,
                })
                .await
                .map_err(backend_error)?;
            collection_page(
                result.entries.into_iter().map(|item| (item.id.clone(), item)),
                page,
                request_id,
                "entries",
                json!({"source_id": source_id, "current_path": result.current_path, "parent_path": result.parent_path}),
            )
        }
        SourceCommand::UpdateAuth(params) => {
            client
                .update_external_source_auth(params)
                .await
                .map_err(backend_error)?;
            Ok(json!({ "updated": true }))
        }
        SourceCommand::Remove { source_id } => {
            client
                .remove_external_source(RemoveExternalSourceInvoke { source_id })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "removed": true }))
        }
    }
}
