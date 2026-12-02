//! The maintenance owner a repository bootstrap (mover or in-process) stamps.

use super::*;

/// The `BootstrapRepositoryOp` maintenance-owner / restamp-policy / alias
/// triple for a repository's bootstrap work spec (M6).
///
/// `suppress` collects every reason bootstrap must not stamp/restamp a
/// maintenance owner AT ALL: `mode: ReadOnly` (a read-only consumer repo
/// connecting read-write to stamp an owner was exactly the bug that let it
/// clobber the primary's — see the bootstrap `read_only` field instead),
/// `spec.maintenance.enabled: false` (a deliberate opt-out), or an
/// externally-authored `Maintenance` already covering the repository (see
/// [`maintenance_covered_by_foreign`] — its own `ownership.owner` has no
/// relation to this repository's lease-derived one). Every one of those is
/// `None`, never merely "stamp with `AnyStale`".
///
/// When not suppressed: `cluster` absent keeps the pre-M6, single-cluster
/// behavior ([`RestampPolicy::AnyStale`], no aliases — at most one cluster's
/// operator ever bootstraps this repository, so any stale owner is provably
/// this operator's own older stamp or kopia's ephemeral pod identity, never
/// another cluster's). `cluster` present cluster-qualifies the owner and
/// requires [`RestampPolicy::OwnFormatsOnly`] plus the PRE-cluster lease as
/// the sole alias — the anti-ping-pong protection two clusters sharing a
/// same-named repository need (see the variant's own doc for why).
pub fn bootstrap_maintenance_owner_plan(
    kind: RepositoryKind,
    namespace: &str,
    name: &str,
    cluster: Option<&str>,
    suppress: bool,
) -> (Option<String>, RestampPolicy, Vec<String>) {
    if suppress {
        return (None, RestampPolicy::AnyStale, Vec::new());
    }
    let owner = kopiur_api::maintenance::kopia_owner_for_lease(
        &kopiur_api::maintenance::managed_lease(kind, namespace, name, cluster),
    );
    match cluster {
        None => (Some(owner), RestampPolicy::AnyStale, Vec::new()),
        Some(_) => {
            let legacy_owner = kopiur_api::maintenance::kopia_owner_for_lease(
                &kopiur_api::maintenance::managed_lease(kind, namespace, name, None),
            );
            (
                Some(owner),
                RestampPolicy::OwnFormatsOnly,
                vec![legacy_owner],
            )
        }
    }
}

/// The maintenance owner an in-process (bare-path filesystem) `Repository`
/// reconcile should stamp UNCONDITIONALLY on the pass that just CREATED the
/// repository — mirrors the mover's create-path stamp
/// (`crates/mover/src/flow/bootstrap/init.rs`) exactly: kopia auto-assigns the controller
/// pod's ephemeral identity as owner on `repository create`, and nothing
/// recognizes that owner yet, so there is no staleness check to apply. This is
/// distinct from — and takes priority over — the connect-to-existing
/// self-heal, which must instead go through [`maintenance_restamp_target`]
/// against the repository's already-recorded owner so it never clobbers a
/// legitimate foreign one.
///
/// Returns `None` on a connect-to-existing pass (`created: false`) so the
/// caller falls through to the self-heal path, and also returns `None`
/// whenever `desired` is `None` — stamping is suppressed altogether
/// (ReadOnly / `spec.maintenance.enabled: false` / foreign-covered) —
/// regardless of `created`.
///
/// Fixes an M6 regression: the in-process create path used to hardcode
/// `created: false` into `maintenance_restamp_target` even right after its own
/// create, so a freshly-created bare-path `Repository` with
/// `identityDefaults.cluster` set recorded the ephemeral pod identity as
/// owner, and `RestampPolicy::OwnFormatsOnly` (required once `cluster` is set)
/// refused to ever restamp it (the recorded owner is neither empty nor a
/// recognized alias) — the managed `Maintenance`'s `takeoverPolicy: Never`
/// then yielded forever. Pre-M6 self-healed this unconditionally; hand-authored
/// owners are a separate concern (see [`bootstrap_maintenance_owner_plan`]'s
/// `suppress` gate).
pub fn in_process_create_owner_target(created: bool, desired: Option<&str>) -> Option<&str> {
    if created { desired } else { None }
}
