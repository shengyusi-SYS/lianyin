use serde_json::Value;

use super::{
    contract::{CliError, CliErrorCode, CliResponse},
    transport::MAX_CLI_FRAME_LENGTH,
};

/// Budget the complete wire response, including the actual request ID and JSON
/// escaping. Callers retain their own query/cursor semantics.
pub(super) struct ResponseBudget {
    data_bytes: usize,
}

impl ResponseBudget {
    pub(super) fn new(request_id: &str) -> Result<Self, CliError> {
        let envelope = encoded_len(&CliResponse::success(request_id, Value::Null))?;
        Ok(Self {
            data_bytes: MAX_CLI_FRAME_LENGTH.saturating_sub(envelope - 4),
        })
    }

    pub(super) fn fits(&self, data: &Value) -> Result<bool, CliError> {
        Ok(encoded_len(data)? <= self.data_bytes)
    }

    /// Re-query from the caller's original position with a smaller limit. The
    /// query owns each page's continuation; truncating an old page would skip items.
    pub(super) async fn fit_query<Fut: Future<Output = Result<(usize, Value), CliError>>>(
        &self,
        mut limit: u32,
        query: impl Fn(u32) -> Fut,
    ) -> Result<Value, CliError> {
        loop {
            let (count, page) = query(limit).await?;
            if self.fits(&page)? {
                return Ok(page);
            }
            if count <= 1 {
                return Err(item_too_large());
            }
            limit = (count / 2) as u32;
        }
    }

    /// Shrink by complete items. Page metadata (including the continuation) is
    /// rebuilt for every candidate; no field or serialized JSON is truncated.
    pub(super) fn fit_prefix(&self, mut count: usize, make_page: impl Fn(usize) -> Value) -> Result<Value, CliError> {
        loop {
            let page = make_page(count);
            if self.fits(&page)? {
                return Ok(page);
            }
            if count <= 1 {
                return Err(item_too_large());
            }
            count /= 2;
        }
    }
}

pub(super) fn item_too_large() -> CliError {
    CliError::new(
        CliErrorCode::ResponseTooLarge,
        "one item or its page metadata exceeds the 64 KiB response budget; reducing the page limit cannot fit this item",
    )
}

fn encoded_len(value: &impl serde::Serialize) -> Result<usize, CliError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|error| CliError::new(CliErrorCode::Internal, format!("failed to serialize CLI data: {error}")))
}
