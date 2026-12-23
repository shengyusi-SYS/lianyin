use lianyin_share::structs::{
    catalog_metadata::{CatalogUpdateDecision, CatalogUpdateView},
    invoke::{
        CancelCatalogUpdateInvoke, DecideCatalogUpdateInvoke, GetCatalogUpdateInvoke, InvokeSenderTrait,
        RetryCatalogUpdateInvoke, StartCatalogUpdateInvoke,
    },
};
use serde_json::{Value, json};

use super::{backend_error, invalid_argument, to_value, validate_page};
use crate::cli::{
    budget::ResponseBudget,
    contract::{CatalogUpdateSummary, CliError, UpdateChoice, UpdateCommand, UpdateDiffCursor},
    invoke_client::InvokeClient,
};

pub(super) async fn dispatch(
    client: &InvokeClient,
    command: UpdateCommand,
    request_id: &str,
) -> Result<Value, CliError> {
    match command {
        UpdateCommand::Start { target } => summary(
            &client
                .start_catalog_update(StartCatalogUpdateInvoke {
                    target,
                    request_id: request_id.to_owned(),
                })
                .await
                .map_err(backend_error)?,
        ),
        UpdateCommand::Status { target } => Ok(client
            .get_catalog_update(GetCatalogUpdateInvoke { target })
            .await
            .map_err(backend_error)?
            .map(|view| summary(&view))
            .transpose()?
            .unwrap_or(Value::Null)),
        UpdateCommand::Diff { target, cursor, limit } => {
            validate_page(limit)?;
            let view = client
                .get_catalog_update(GetCatalogUpdateInvoke { target })
                .await
                .map_err(backend_error)?;
            let Some(view) = view else {
                return if cursor.is_some() {
                    Err(invalid_argument(
                        "comparison expired; run update diff again without a cursor",
                    ))
                } else {
                    Ok(Value::Null)
                };
            };
            let offset = match cursor {
                Some(cursor) => {
                    if cursor.operation_id != view.operation_id || cursor.revision != view.revision {
                        return Err(invalid_argument(
                            "comparison changed; run update diff again without a cursor",
                        ));
                    }
                    if cursor.offset >= view.differences.len() {
                        return Err(invalid_argument(
                            "comparison cursor is outside this view; run update diff again without a cursor",
                        ));
                    }
                    cursor.offset
                }
                None => 0,
            };
            let count = (view.differences.len() - offset).min(limit as usize);
            let metadata = summary(&view)?;
            ResponseBudget::new(request_id)?.fit_prefix(count, |count| {
                let next_offset = offset + count;
                let has_more = next_offset < view.differences.len();
                let mut page = metadata.clone();
                page["differences"] = json!(&view.differences[offset..next_offset]);
                page["has_more"] = json!(has_more);
                page["next_cursor"] = json!(has_more.then(|| UpdateDiffCursor {
                    operation_id: view.operation_id.clone(),
                    revision: view.revision,
                    offset: next_offset,
                }));
                page
            })
        }
        UpdateCommand::Decide {
            operation_id,
            view_revision,
            choice,
        } => summary(
            &client
                .decide_catalog_update(DecideCatalogUpdateInvoke {
                    operation_id,
                    view_revision,
                    decision: match choice {
                        UpdateChoice::AcceptSource => CatalogUpdateDecision::AcceptRemaining,
                        UpdateChoice::KeepLocal => CatalogUpdateDecision::KeepRemaining,
                    },
                })
                .await
                .map_err(backend_error)?,
        ),
        UpdateCommand::Stop { operation_id } => {
            let view = client
                .cancel_catalog_update(CancelCatalogUpdateInvoke { operation_id: operation_id.clone() })
                .await
                .map_err(backend_error)?
                .ok_or_else(|| backend_error(format!(
                    "Update {operation_id} is no longer retained; cancellation was not confirmed. Check update status using the original local target."
                )))?;
            summary(&view)
        }
        UpdateCommand::Retry { operation_id } => summary(
            &client
                .retry_catalog_update(RetryCatalogUpdateInvoke {
                    operation_id,
                    request_id: request_id.to_owned(),
                })
                .await
                .map_err(backend_error)?,
        ),
    }
}

// Short observations and mutations never attach a full metadata comparison.
// `diff` explicitly reads the current review, using the same operation/revision.
fn summary(view: &CatalogUpdateView) -> Result<Value, CliError> {
    to_value(CatalogUpdateSummary::from(view))
}
