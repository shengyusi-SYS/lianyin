use serde::Serialize;
use serde_json::{Value, json};

use super::{to_value, validate_page};
use crate::cli::{
    budget::ResponseBudget,
    contract::{CliError, CollectionPage},
};

pub(super) const ORDERED_PAGE_LIMIT: u32 = 2000;

pub(super) fn offset_page(mut data: Value, offset: u32, count: usize, has_more: bool) -> Result<Value, CliError> {
    data["next_offset"] = if has_more {
        let next = offset
            .checked_add(count as u32)
            .filter(|next| *next > offset)
            .ok_or_else(|| super::backend_error("ordered page did not advance"))?;
        json!(next)
    } else {
        Value::Null
    };
    Ok(data)
}

/// Page an existing in-memory collection. Callers supply its unique stable ID
/// and original result field; database queries retain their own pushed-down paging.
pub(super) fn collection_page<T: Serialize>(
    items: impl IntoIterator<Item = (String, T)>,
    page: CollectionPage,
    request_id: &str,
    field: &str,
    metadata: Value,
) -> Result<Value, CliError> {
    validate_page(page.limit)?;
    let mut items: Vec<_> = items
        .into_iter()
        .filter(|(id, _)| page.cursor.as_ref().is_none_or(|cursor| id > cursor))
        .collect();
    items.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    // One lookahead item is enough to retain has_more after budget shrinking.
    items.truncate(page.limit as usize + 1);
    let count = items.len().min(page.limit as usize);
    let values = items
        .iter()
        .take(count)
        .map(|(_, item)| to_value(item))
        .collect::<Result<Vec<_>, _>>()?;
    ResponseBudget::new(request_id)?.fit_prefix(count, |count| {
        let has_more = count < items.len();
        let next_cursor = has_more.then(|| &items[count - 1].0);
        let mut result = metadata.clone();
        result[field] = json!(&values[..count]);
        result["has_more"] = json!(has_more);
        result["next_cursor"] = json!(next_cursor);
        result
    })
}
