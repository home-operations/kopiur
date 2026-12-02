//! Paginating a listing, and refusing one that matched more than the cap.

use kopiur_ui_model::views::Page;

use crate::api::problem::{ApiError, problem};

/// **Pure.** Cut `items` down to the `offset`/`limit` window, keeping the totals
/// the SPA needs to render "showing 21-40 of 137".
///
/// `offset` past the end yields an empty page rather than an error: a user who
/// deep-links page 9 of a list that has since shrunk should see an empty table,
/// not a 400.
pub fn paginate<T>(items: Vec<T>, offset: usize, limit: usize) -> Page<T> {
    let total = items.len();
    let page = items.into_iter().skip(offset).take(limit).collect();
    Page {
        items: page,
        total,
        offset,
        limit,
    }
}

/// The 422 a listing answers when the caller's filter selected more rows than
/// the deployment will assemble.
///
/// A cap rather than a silent truncation: a snapshot table that quietly dropped
/// rows would be read as "these are all my backups".
pub fn list_too_large(kind: &str, matched: usize, cap: usize) -> ApiError {
    problem(
        422,
        "list-too-large",
        format!("{matched} {kind} matched, more than the {cap} this UI will list at once."),
        "Listing them all would use too much memory.",
        "filter by repository or policy, or raise KOPIUR_UI_SNAPSHOT_LIST_CAP",
    )
}
