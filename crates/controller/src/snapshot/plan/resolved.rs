//! What a run pins into `status.resolved` (repository ref, sources, credential
//! projection), reading those pins back, the backfill for rows that predate them,
//! and resolving a `Snapshot`'s origin.

use kopiur_api::common::{CredentialProjection, RepositoryRef};
use kopiur_api::{Origin, Snapshot, SnapshotPolicy};
use kopiur_mover::workspec::MoverWorkSpec;
use kube::ResourceExt;

/// Normalize a recipe's `repository` ref for pinning into
/// `status.resolved.repository` (ADR §3.4, frozen at run time): a namespaced
/// `Repository` ref pins the namespace it actually resolved against (the
/// recipe's own namespace when unset) so the deletion path can re-resolve it
/// after the recipe is gone; a `ClusterRepository` ref pins none (the webhook
/// forbids one). Exhaustive over [`RepositoryKind`](kopiur_api::common::RepositoryKind) (ADR §5.5).
pub fn pinned_repository_ref(r: &RepositoryRef, config_ns: &str) -> RepositoryRef {
    // The one shared normal form (hoisted to the api crate so mint-time pins —
    // schedule fan-out, CLI `snapshot now`, adoption — normalize identically).
    kopiur_api::common::normalized_repository_ref(r, config_ns)
}

/// Build the `status.resolved` body frozen at run time (ADR §3.4): the
/// normalized repository ref ([`pinned_repository_ref`]) plus the concrete
/// source (PVC, when the recipe names one, and the kopia source path the work
/// spec actually snapshots). Pure — unit-tested without a cluster.
pub fn resolved_run_status(
    config: &SnapshotPolicy,
    namespace: &str,
    work_spec: &MoverWorkSpec,
    repo_ref: &RepositoryRef,
    cache: kopiur_api::common::ResolvedCache,
) -> kopiur_api::snapshot::ResolvedSnapshot {
    let config_ns = config.namespace().unwrap_or_else(|| namespace.to_string());
    let pvc = config
        .spec
        .sources
        .first()
        .and_then(|s| s.pvc.as_ref())
        .map(|p| format!("{namespace}/{}", p.name));
    kopiur_api::snapshot::ResolvedSnapshot {
        // `repo_ref` is threaded by the caller (pure fn, no error path):
        // multi-repo pin selection lands in M8.
        repository: Some(pinned_repository_ref(repo_ref, &config_ns)),
        sources: vec![kopiur_api::snapshot::ResolvedSource {
            pvc,
            source_path: Some(work_spec.identity.source_path.clone()),
        }],
        credential_projection: Some(projection_to_pin(config)),
        // #613: the budgets the mover was given, and the capacity they fit.
        cache: Some(cache),
    }
}

/// The recipe's credential-projection opt-in, normalized for freezing into
/// `status.resolved` (#255). An absent `spec.credentialProjection` yields an explicit
/// `enabled: false` rather than `None`: the deletion path reads `None` as "this run
/// predates the pin", so a recipe that never opted in must not be indistinguishable
/// from one that was never recorded — otherwise the backfill could never converge and
/// would re-read the recipe on every steady-state pass, forever.
pub fn projection_to_pin(config: &SnapshotPolicy) -> CredentialProjection {
    config
        .spec
        .credential_projection
        .clone()
        .unwrap_or_default()
}

/// The credential-projection opt-in pinned into `status.resolved` at run time.
/// `None` means the `Snapshot` predates the pin (or never ran) — NOT that projection
/// was off; conflating the two is the bug the pin exists to fix (#255).
pub(in crate::snapshot) fn pinned_projection(backup: &Snapshot) -> Option<&CredentialProjection> {
    backup
        .status
        .as_ref()?
        .resolved
        .as_ref()?
        .credential_projection
        .as_ref()
}

/// The repository ref pinned into `status.resolved.repository` at run time.
/// `None` means the `Snapshot` predates the pin (pre-#255 fleet) — the
/// mass-deletion breaker's per-repo count treats an unpinned `Snapshot` as
/// conservatively unattributable to any one repository. `pub` (not
/// `pub(in crate::snapshot)`, unlike its `pinned_projection` sibling): the deletion
/// gauge observer in `crate::metrics` reads it too.
pub fn pinned_repository(backup: &Snapshot) -> Option<&RepositoryRef> {
    backup
        .status
        .as_ref()?
        .resolved
        .as_ref()?
        .repository
        .as_ref()
}

/// Whether a `Snapshot`'s `status.resolved.repository` pin needs backfilling:
/// the pin is absent AND the `Snapshot` has a `policyRef` to resolve one from.
/// A `Snapshot` with no `policyRef` (discovered/manual)
/// has no recipe to pin from and stays in the conservative unpinned bucket —
/// that is the documented, accepted outcome, not a bug. Pure so the backfill's
/// IO gate (`crate::snapshot::backfill_projection_pin`) is unit-tested without a cluster.
pub(in crate::snapshot) fn needs_repository_backfill(backup: &Snapshot) -> bool {
    backup.spec.policy_ref.is_some() && pinned_repository(backup).is_none()
}

/// Build the partial `status.resolved` JSON merge-patch body for
/// `crate::snapshot::backfill_projection_pin`: only the keys that actually need
/// backfilling, so a `Snapshot` needing just one of the two pins never
/// clobbers (or redundantly re-writes) the other. `None` when neither pin
/// needs backfilling — the caller skips the patch entirely.
///
/// `repo_ref` is the row's EFFECTIVE repository
/// ([`kopiur_api::snapshot::effective_repository_ref`] — the spec pin for a
/// multi-repo fan-out child). `None` means the repository is UNKNOWABLE for
/// this row (a pre-feature child of a now-multi-repo policy with no pin):
/// the repository half is then SKIPPED — never guessed — and the row stays in
/// the breaker's conservative unpinned bucket until the policy reconciler's
/// spec-pin backfill (or deletion) resolves it.
pub(in crate::snapshot) fn backfill_patch_body(
    config: &SnapshotPolicy,
    namespace: &str,
    needs_projection: bool,
    needs_repository: bool,
    repo_ref: Option<&RepositoryRef>,
) -> Option<serde_json::Value> {
    let repo_backfill = match (needs_repository, repo_ref) {
        (true, Some(r)) => Some(r),
        // Unknowable (multi-repo + unpinned pre-feature row): skip, never guess.
        (true, None) | (false, _) => None,
    };
    if !needs_projection && repo_backfill.is_none() {
        return None;
    }
    let mut resolved = serde_json::Map::new();
    if needs_projection {
        resolved.insert(
            "credentialProjection".to_string(),
            serde_json::json!(projection_to_pin(config)),
        );
    }
    if let Some(repo_ref) = repo_backfill {
        let config_ns = config.namespace().unwrap_or_else(|| namespace.to_string());
        resolved.insert(
            "repository".to_string(),
            serde_json::json!(pinned_repository_ref(repo_ref, &config_ns)),
        );
    }
    Some(serde_json::json!({ "resolved": resolved }))
}

/// Resolve a `Snapshot`'s origin from its status (canonical) or its
/// `kopiur.home-operations.com/origin` label, via the total [`Origin::parse`].
///
/// - No marker at all (no `status.origin`, no label) ⇒ `Some(Manual)`: a bare
///   `kubectl create` — unchanged from the pre-parse behavior.
/// - A label that parses ⇒ that origin — unchanged.
/// - A label that does NOT parse ⇒ **`None`**. This is the one behavior
///   change: the old `_ => Origin::Manual` arm classified an unrecognized
///   origin string (a typo, a forged label, or a row written by a NEWER
///   operator during version skew) as `Manual` — routing a foreign row into
///   the backup-run machinery, where `reconcile_inner` mints a mover Job for a
///   snapshot this build does not understand. Every caller must handle `None`
///   conservatively (warn + inert handling — the `Discovered`-shaped
///   direction: never mint a Job, never delete, never retain-count), and must
///   NEVER fold it back to `Manual`.
pub fn resolve_origin(b: &Snapshot) -> Option<Origin> {
    if let Some(o) = b.status.as_ref().and_then(|s| s.origin) {
        return Some(o);
    }
    match b
        .labels()
        .get(crate::consts::ORIGIN_LABEL)
        .map(String::as_str)
    {
        None => Some(Origin::Manual),
        Some(label) => Origin::parse(label),
    }
}
