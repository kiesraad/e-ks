use serde::Deserialize;

/// A new order posted by a sortable table, together with the order the page
/// showed before the change. A handler refuses the change with
/// [`crate::AppError::Conflict`] when `previous` no longer matches the stored
/// order: the page is stale and has to be refreshed.
#[derive(Debug, Deserialize)]
pub struct ReorderPayload<Id> {
    /// The order the page showed before this change.
    pub previous: Vec<Id>,
    /// The new order.
    pub order: Vec<Id>,
}
