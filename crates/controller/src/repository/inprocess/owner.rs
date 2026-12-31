//! The in-process arm's maintenance-owner stamp / self-heal, for both
//! repository kinds (arbiter verdict CTL-C-2: the cluster arm used to skip it,
//! so a bare-path `ClusterRepository` with `identityDefaults.cluster` set kept
//! the controller pod's ephemeral identity as kopia's maintenance owner and its
//! managed Maintenance (`takeoverPolicy: Never`) yielded forever).

use kopiur_kopia::DirectClient;
use kopiur_mover::workspec::RestampPolicy;

use crate::context::Context;
use crate::io;
use crate::repository::shared::RepoObject;

/// The maintenance-owner plan for this repository — the desired owner (or
/// `None`: never stamp), the restamp policy and the legacy aliases — gated
/// exactly like the mover work specs ([`io::bootstrap_maintenance_owner_plan`]):
/// never for a ReadOnly repo (a consumer must not clobber the primary's owner),
/// a deliberate `spec.maintenance.enabled: false`, or a repository an
/// externally-authored Maintenance already covers.
pub(crate) fn owner_stamp_plan<R: RepoObject>(
    ctx: &Context,
    repo: &R,
    name: &str,
    job_ns: &str,
) -> (Option<String>, RestampPolicy, Vec<String>) {
    let cluster = repo.any().identity_cluster().filter(|c| !c.is_empty());
    let maintenance_enabled = repo.spec_maintenance().is_none_or(|m| m.enabled);
    let foreign_maintenance =
        io::maintenance_covered_by_foreign(ctx, R::KIND, R::KIND_STR, name, repo.referrer_ns());
    let suppress =
        !repo.any().mode().allows_writes() || !maintenance_enabled || foreign_maintenance;
    io::bootstrap_maintenance_owner_plan(R::KIND, job_ns, name, cluster, suppress)
}

/// Stamp/self-heal the maintenance owner on the in-process (bare-path
/// filesystem) path, mirroring the mover's bootstrap stamp/self-heal exactly
/// (`crates/mover/src/flow/bootstrap/`) — including the create-vs-connect split: a
/// repository THIS reconcile just created stamps the desired owner
/// unconditionally (kopia recorded the controller pod's ephemeral identity as
/// owner, and nothing recognizes it yet, so there is no staleness check to
/// apply); a connect-to-existing repository instead goes through the shared
/// `maintenance_restamp_target` decision against its recorded owner.
///
/// M6 regression fixed here: this used to hardcode `created: false` into
/// `maintenance_restamp_target` even right after an in-process create, so a
/// freshly-created bare-path repository with `identityDefaults.cluster` set
/// recorded the ephemeral pod identity as owner and
/// `RestampPolicy::OwnFormatsOnly` (required once `cluster` is set) refused to
/// ever restamp it (not empty, not a recognized alias) — the managed
/// Maintenance's `takeoverPolicy: Never` then yielded forever. `maintenance set
/// --owner` is NOT owner-gated, so re-stamping is always safe once we decide to
/// do it. Best-effort — never fails the reconcile.
pub(crate) async fn stamp_maintenance_owner<R: RepoObject>(
    ctx: &Context,
    repo: &R,
    name: &str,
    job_ns: &str,
    client: &DirectClient,
    created: bool,
) {
    let (desired, policy, aliases) = owner_stamp_plan(ctx, repo, name, job_ns);
    if let Some(owner) = io::in_process_create_owner_target(created, desired.as_deref()) {
        // Unconditional stamp on a repository THIS reconcile created — see above.
        match client.maintenance_set_owner(owner).await {
            Ok(()) => {
                tracing::info!(%owner, "recorded maintenance owner on new filesystem repository")
            }
            Err(e) => {
                tracing::warn!(%owner, class = %e.class(), "could not record maintenance owner on new repository; maintenance may need takeoverPolicy=Force once")
            }
        }
    } else if let Some(desired) = desired.as_deref() {
        match client.maintenance_info().await {
            Ok(info) => {
                // `created` is `false` here (the `if` above already handled the
                // create case) — a genuine connect-to-existing self-heal pass.
                // `seeded` is `false` too: a bare-path filesystem repository can
                // never be seeded (admission refuses `spec.seed` on one — seeding
                // runs in the mover, and a bare path is controller-only).
                if let Some(owner) = kopiur_mover::workspec::maintenance_restamp_target(
                    false,
                    false,
                    Some(desired),
                    policy,
                    &aliases,
                    &info.owner,
                ) {
                    match client.maintenance_set_owner(owner).await {
                        Ok(()) => {
                            tracing::info!(%owner, stale = %info.owner, "re-stamped maintenance owner on filesystem repository")
                        }
                        Err(e) => {
                            tracing::warn!(%owner, class = %e.class(), "could not re-stamp maintenance owner; maintenance may need takeoverPolicy=Force once")
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!(class = %e.class(), "could not read maintenance owner to self-heal; continuing")
            }
        }
    }
}
