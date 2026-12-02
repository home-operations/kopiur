//! The mutating endpoints: snapshot-now, restore, suspend/resume, maintenance
//! run, replication run, catalog scan, and snapshot deletion.
//!
//! Each one builds the same request type the CLI does (`kopiur_ops::actions`) and
//! applies it under the caller's impersonated identity with the
//! [`crate::config::FIELD_MANAGER`] field manager, so a change made in the UI is
//! attributable in `managedFields` and identical to the one `kubectl kopiur`
//! would have made.
//!
//! # What this module is allowed to decide
//!
//! Almost nothing. A handler here does exactly four things: resolve the caller's
//! impersonating client, translate one `kopiur_ui_model::requests` body into the
//! `kopiur_ops` request type, call the shared builder plus the shared IO, and
//! turn the result into an [`ActionReceipt`]. Every decision that could differ
//! between the CLI and the UI — how a `Snapshot` is named, which cells a fan-out
//! mints, what a run-request annotation says — lives in `kopiur_ops` and is
//! shared verbatim. The translation below is therefore mechanical, and its tests
//! assert the mechanics rather than the semantics.
//!
//! # A write-consequential read is never served from the reflector
//!
//! Nothing in this module touches [`crate::cache::Source`]. The read side may
//! answer from the watch-fed reflector — a page rendering a policy one watch-lag
//! stale is a cosmetic problem — but a mutation's *input* is not a view. The
//! `SnapshotPolicy` that `snapshot-now` reads is what decides how many `Snapshot`
//! CRs get created and against which repositories, so it is fetched live through
//! the caller's own impersonated client. Staleness there would not misrender a
//! page; it would create the wrong backups. The rule is absolute rather than
//! per-read so it stays greppable: `actions/` contains zero references to
//! `app.source`.
//!
//! # Why the string fields are parsed here and not in the wire types
//!
//! `SuspendBody::kind`, `MaintenanceRunBody::mode` and `ScanCatalogBody::kind`
//! are `String` on the wire, because `kopiur-ui-model` is the SPA's type source
//! and must not depend on `kopiur-ops`. The closed enums they name live in
//! `kopiur_ops`/`kopiur_api`, so the parse happens at the edge — once, in one
//! table per family, with an exhaustive `match` on the way out and a 400 naming
//! every accepted spelling on the way in. A body that names a kind this build
//! does not know is refused; it never falls through to a default.
//!
//! # The receipts are deliberately thin
//!
//! An action's answer is "we asked, here is what was created or when it was
//! requested" — never the finished outcome. Snapshots, restores, maintenance and
//! replication all run as mover Jobs the operator schedules, so the UI reports
//! the accepted request (`201` for the CRs it created, `202` for the annotations
//! it stamped) and lets the SPA watch the object's status for the rest.
//!
//! [`ActionReceipt`]: kopiur_ui_model::views::ActionReceipt

use axum::Router;
use axum::routing::{delete, post};

use crate::AppState;
use crate::auth::mutation_guard;

mod extract;
mod handlers;
mod receipts;
mod restore_mapping;
mod targets;

pub use extract::ApiJson;
use handlers::{
    delete_snapshot, maintenance_run, replication_run, restore, scan_catalog, set_suspended,
    snapshot_now,
};

/// Every mutating route, gated by [`mutation_guard`].
///
/// Mounted by [`crate::app`] under `/api/v1`, inside the identity middleware —
/// the guard here is the CSRF half, the middleware outside is the impersonation
/// half, and a route that escaped either would be a wiring bug rather than a
/// degraded mode (`CurrentIdentity` answers 500 rather than guessing a caller).
///
/// The layer is applied after every route is registered, so it covers all of
/// them; a route appended *below* the `.layer(..)` call would silently skip the
/// CSRF check, which is why nothing may follow it.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/actions/snapshot-now", post(snapshot_now))
        .route("/actions/restore", post(restore))
        .route("/actions/suspend", post(set_suspended))
        .route("/actions/maintenance-run", post(maintenance_run))
        .route("/actions/replication-run", post(replication_run))
        .route("/actions/scan-catalog", post(scan_catalog))
        .route("/snapshots/{namespace}/{name}", delete(delete_snapshot))
        .layer(axum::middleware::from_fn(mutation_guard))
}

// --- body extraction --------------------------------------------------------

#[cfg(test)]
mod tests;
