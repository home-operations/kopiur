//! One validating + mutating admission handler per CRD (ADR §5.3, §2.2 principle 8).
//!
//! Each handler follows the same shape, so behavior is consistent and every handler
//! is a thin adapter over the shared `kopiur_api::validate` validators — **no forked
//! validation logic** (SKILL hard-rule 4):
//!
//! 1. Decode the typed spec from the incoming `DynamicObject` (`object.data["spec"]`).
//!    A decode failure denies with a clear message (fail closed).
//! 2. Run the corresponding `validate_*` aggregate. A non-empty `Vec<ValidationError>`
//!    denies with **all** messages joined, so a user sees every problem in one apply.
//! 3. Apply mutating defaults as a JSON patch (RFC 6902) on the `AdmissionResponse`
//!    via `AdmissionResponse::with_patch`.
//! 4. For consumer CRs referencing a `ClusterRepository`, enforce the
//!    `allowedNamespaces` tenancy gate (fail closed) — see [`crate::tenancy`].
//!
//! A reference whose target does not exist YET is always **admitted** (with an
//! admission warning), never denied: GitOps apply order and `--dry-run=server`
//! must not be enforced at admission (issue #677). Every referent read goes
//! through [`crate::referent::fetch`] (ratchet-enforced), and checks that need
//! the referent are deferred to the controller, which re-enforces tenancy.
//!
//! Module map: `decode` / `response` (shared request/response plumbing),
//! `tenancy_gate` (the consumer-side tenancy adapter), `server_access` (checks
//! against a repository behind a kopia server), and one module per
//! admitted kind family — `snapshot_policy`, `snapshot`, `snapshot_schedule`,
//! `restore`, `maintenance`, `replication`, `repository`.

mod decode;
mod maintenance;
mod replication;
mod repository;
mod response;
mod restore;
mod server_access;
mod snapshot;
mod snapshot_policy;
mod snapshot_schedule;
mod tenancy_gate;

pub(crate) use replication::resolve_source_backend;

use kopiur_api as api;

use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse};

use maintenance::handle_maintenance;
use replication::{handle_repository_replication, handle_snapshot_replication};
use repository::{handle_cluster_repository, handle_repository};
use restore::handle_restore;
use snapshot::handle_snapshot;
use snapshot_policy::handle_snapshot_policy;
use snapshot_schedule::handle_snapshot_schedule;

/// The finalizer that ties a kopia snapshot's lifecycle to its `Snapshot` CR (ADR §4.5).
/// Single definition shared with the controller via `kopiur-api` so the two can't drift.
pub use api::consts::SNAPSHOT_CLEANUP_FINALIZER;

/// Dispatch a decoded `AdmissionRequest` to the handler for its `kind`.
///
/// Unknown kinds are allowed (the webhook only registers for kopiur.home-operations.com kinds; an
/// unexpected kind reaching us is not a reason to block the cluster). The `client`
/// is used only for `ClusterRepository` tenancy resolution; `None` forces those
/// checks to fail closed.
///
/// This is the **single deny choke point** (ADR §5.5): every handler returns
/// `Result<AdmissionResponse, AdmissionError>`, and only this `match` turns a
/// typed [`AdmissionError`](crate::error::AdmissionError) into `AdmissionResponse::deny` — grep for `.deny(`
/// and this is the one production call. The denial is logged with its stable
/// [`AdmissionError::reason`](crate::error::AdmissionError::reason) label.
pub async fn dispatch(
    req: &AdmissionRequest<DynamicObject>,
    client: Option<&Client>,
) -> AdmissionResponse {
    let base = AdmissionResponse::from(req);
    let result = match req.kind.kind.as_str() {
        "SnapshotPolicy" => handle_snapshot_policy(req, base, client).await,
        "Snapshot" => handle_snapshot(req, base, client).await,
        "SnapshotSchedule" => handle_snapshot_schedule(req, base),
        "Restore" => handle_restore(req, base, client).await,
        "Maintenance" => handle_maintenance(req, base, client).await,
        "RepositoryReplication" => handle_repository_replication(req, base, client).await,
        "SnapshotReplication" => handle_snapshot_replication(req, base, client).await,
        "ClusterRepository" => handle_cluster_repository(req, base, client).await,
        "Repository" => handle_repository(req, base, client).await,
        other => {
            tracing::warn!(
                kind = other,
                "admission request for unregistered kind; allowing"
            );
            Ok(base)
        }
    };
    match result {
        Ok(resp) => resp,
        Err(err) => {
            tracing::info!(
                kind = %req.kind.kind,
                name = %req.name,
                namespace = req.namespace.as_deref().unwrap_or(""),
                reason = err.reason(),
                error = %err,
                "denying admission"
            );
            AdmissionResponse::from(req).deny(err.to_string())
        }
    }
}

#[cfg(test)]
mod tests;
