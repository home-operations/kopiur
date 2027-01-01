//! Projecting a repository's `spec.maintenance` into an operator-managed
//! `Maintenance` CR and surfacing the `MaintenanceConfigured` condition.

use super::*;

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::ObjectReference;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, OwnerReference};
use kube::api::DeleteParams;
use kube::{Api, Resource};
use serde::de::DeserializeOwned;

use kopiur_api::common::RepositoryRef;
use kopiur_api::maintenance::{
    MaintenanceSpec, Ownership, RepositoryMaintenanceSpec, default_maintenance_schedule,
};

use crate::consts::{CHECK_MAINTENANCE_ACTION, MAINTENANCE_CONFIGURED_CONDITION};
use crate::error::Result;

/// Build the operator-managed `Maintenance` CR projected from a repository's
/// `spec.maintenance` (ADR §3.7). Pure — the reconciler server-side-applies the
/// result. Naming is 1:1 with the repository (at most one `Maintenance` per
/// repository); the `ownership.owner` lease string is deterministic so the same
/// repository always claims the same lease.
///
/// `placement_namespace` is where the (namespaced) `Maintenance` lives: the
/// repository's own namespace for a `Repository`, or the resolved placement
/// namespace for a `ClusterRepository`. The `repository` ref omits a namespace —
/// a `Repository` ref resolves via the Maintenance's own namespace, and a
/// `ClusterRepository` ref must not carry one.
///
/// `cluster` is `spec.identityDefaults.cluster` (M6): when set, the lease is
/// cluster-qualified (`managed_lease`'s 4-segment format) and the PRE-cluster
/// lease is recorded as the sole owner alias — the migration path so a
/// repository that turns cluster identity on doesn't yield its own lease to
/// what now looks like a foreign owner (`lease_held_by_other`). This CR is
/// only ever projected while maintenance is `enabled` (see
/// [`ensure_maintenance`]'s `Manage` arm), so "an alias exists only where
/// maintenance actually runs" holds structurally — there is no managed
/// `Maintenance` at all to carry a stale alias once disabled.
pub fn build_managed_maintenance(
    kind: RepositoryKind,
    name: &str,
    placement_namespace: &str,
    spec: &RepositoryMaintenanceSpec,
    owner: OwnerReference,
    cluster: Option<&str>,
) -> Maintenance {
    let owner_lease =
        kopiur_api::maintenance::managed_lease(kind, placement_namespace, name, cluster);
    let owner_aliases = if cluster.is_some() {
        vec![kopiur_api::maintenance::managed_lease(
            kind,
            placement_namespace,
            name,
            None,
        )]
    } else {
        Vec::new()
    };
    let mut m = Maintenance::new(
        name,
        MaintenanceSpec {
            repository: RepositoryRef {
                kind,
                name: name.to_string(),
                namespace: None,
            },
            schedule: spec
                .schedule
                .clone()
                .unwrap_or_else(default_maintenance_schedule),
            ownership: Ownership {
                owner: owner_lease,
                owner_aliases,
                takeover_policy: spec.takeover_policy.unwrap_or_default(),
            },
            mover: spec.mover.clone(),
            failure_policy: spec.failure_policy.clone(),
            // Repo-managed maintenance runs where the repository's Secret already
            // lives (its own / the operator namespace), so it never needs projection.
            credential_projection: None,
            readiness: None,
        },
    );
    m.metadata = child_meta(name, placement_namespace, BTreeMap::new(), Some(owner));
    m
}

/// Project a repository's `spec.maintenance` into an operator-managed
/// `Maintenance` CR, honoring an externally-authored one, and surface the
/// `MaintenanceConfigured` status condition + `kopiur_repository_maintenance_configured`
/// gauge. The replacement for the old "warn when missing" check: maintenance is
/// **default-managed** (ADR §3.7), so the common path creates a `Maintenance`
/// rather than nagging.
///
/// Behavior (see also the design matrix in the plan):
/// - `enabled` (default) **and no foreign Maintenance** → server-side-apply the
///   managed `Maintenance` (create or converge). Condition `True`.
/// - a **foreign** (user-authored) `Maintenance` referencing the repo exists →
///   defer to it; delete any stale managed one. Condition `True`. This holds
///   regardless of `enabled` — `enabled: false` never ignores a user's Maintenance.
/// - `enabled: false` and **no** Maintenance covers it → delete any managed one;
///   condition `False` (reason `MaintenanceDisabled`), **no Warning event** (a
///   deliberate opt-out).
/// - a repository behind a **kopia server** ([`MaintenanceRunner::Server`]) → delete any
///   managed one, whatever else exists; condition `False` (reason `ManagedByServer`), no
///   Warning event: nothing here needs fixing.
/// - `ClusterRepository` whose managed Maintenance has no resolvable placement
///   namespace → condition `False` + Warning (`MaintenanceNamespaceUnresolved`).
/// - enabled, but the managed `Maintenance` **could not be applied** (a failed SSA, or an
///   un-buildable owner ref) → condition `False` + Warning (`MaintenanceApplyFailed`),
///   naming the namespace and the error. This state used to be reported as
///   `MaintenanceDisabled` — "you set spec.maintenance.enabled: false", which was simply
///   untrue and pointed the operator at the wrong knob (#231).
///
/// Every not-covered state says WHY it is not covered, and the condition is re-evaluated on
/// every reconcile (including the steady-state object-store pass), so a wrong value written
/// during a bootstrap race self-corrects instead of freezing (#231). The Warning Event is
/// published only when the condition actually changes — the condition is the durable
/// signal, the Event marks the transition.
///
/// Degrade-not-crash: if the shared informer store has not synced yet, the whole
/// step is skipped (the `.watches` trigger + periodic requeue re-run it warm), so
/// a cold cache never deletes a managed CR or emits a false signal. `metric_kind`
/// doubles as the owner-reference kind (`"Repository"`/`"ClusterRepository"`);
/// `match_namespace` is the repository's namespace for ref-matching (`None` for a
/// `ClusterRepository`); `placement_namespace` is where the namespaced managed
/// `Maintenance` lives (`None` → unresolved, only possible for a `ClusterRepository`).
/// `cluster` is `spec.identityDefaults.cluster` (M6); threaded straight to
/// [`build_managed_maintenance`] so the managed CR's lease format and alias
/// follow the SAME live spec value this reconcile observed — SSA converges it
/// promptly on a cluster change with no separate bootstrap/migration step.
#[allow(clippy::too_many_arguments)]
pub async fn ensure_maintenance<K>(
    ctx: &Context,
    api: &Api<K>,
    obj: &K,
    regarding: &ObjectReference,
    kind: RepositoryKind,
    metric_kind: &str,
    metric_namespace: &str,
    match_namespace: Option<&str>,
    placement_namespace: Option<&str>,
    name: &str,
    runner: MaintenanceRunner,
    maintenance: Option<&RepositoryMaintenanceSpec>,
    cluster: Option<&str>,
    existing_conditions: &[Condition],
    observed_generation: Option<i64>,
) where
    K: crate::metrics::Owned + DeserializeOwned + Clone + std::fmt::Debug,
{
    if !ctx.maintenance_synced.load(Ordering::Relaxed) {
        return;
    }

    let spec = maintenance.cloned().unwrap_or_default();

    let (foreign, managed) = classify_maintenance(
        ctx.maintenance_store.state().iter().map(|m| (**m).clone()),
        kind,
        metric_kind,
        name,
        match_namespace,
    );

    // Exhaustive match on the pure decision so every state is handled (ADR §5.5), and the
    // OBSERVED outcome — including "we tried to manage it and could not" — is carried out
    // as a closed [`MaintenanceCoverage`] rather than collapsed into a boolean.
    let coverage = match maintenance_action(
        runner,
        foreign,
        managed.is_some(),
        placement_namespace.is_some(),
    ) {
        MaintenanceAction::Manage => {
            let ns = placement_namespace.expect("Manage implies a resolved placement namespace");
            apply_managed_maintenance(
                ctx,
                obj,
                kind,
                metric_kind,
                ns,
                name,
                &spec,
                cluster,
                managed.is_some(),
            )
            .await
        }
        MaintenanceAction::Unmanage => {
            // Disabled, behind a kopia server, or a foreign Maintenance now covers the
            // repo: remove the operator-managed one (idempotent; ignore NotFound).
            if let Some(existing) = &managed {
                delete_managed_maintenance(ctx, existing, metric_namespace, name).await;
            }
            coverage_without_managed(runner, foreign)
        }
        MaintenanceAction::Unresolved => MaintenanceCoverage::Unresolved,
        MaintenanceAction::Leave => coverage_without_managed(runner, foreign),
    };

    let covered = matches!(
        coverage,
        MaintenanceCoverage::CoveredByForeign | MaintenanceCoverage::CoveredByManaged
    );
    ctx.metrics
        .set_repository_maintenance_configured(obj, covered);

    let (status, reason, message, warn) = maintenance_condition(&coverage, metric_kind, name);

    // Publish the Warning while the problem PERSISTS, not just when the condition flips.
    // Kubernetes aggregates repeats of an identical Event (bumping its count and
    // lastTimestamp rather than minting new objects), so re-publishing keeps the signal
    // alive for `kubectl describe` and Event-driven alerting; gating it on a condition
    // change instead would emit exactly one Event ever and then go silent forever once it
    // aged out of the Event TTL — while kopia storage quietly never got reclaimed.
    if warn {
        publish_warning_event_on_ref(ctx, regarding, reason, CHECK_MAINTENANCE_ACTION, &message)
            .await;
    }

    patch_maintenance_condition(
        api,
        name,
        existing_conditions,
        (status, reason, &message),
        observed_generation,
    )
    .await;
}

/// The [`MaintenanceAction::Manage`] arm of [`ensure_maintenance`]: build and
/// server-side-apply the managed `Maintenance` in `ns`, reporting the OBSERVED
/// coverage. `managed_exists` is whether the managed CR is already in the store —
/// it decides whether a failed apply un-covers the repository.
#[allow(clippy::too_many_arguments)]
async fn apply_managed_maintenance<K>(
    ctx: &Context,
    obj: &K,
    kind: RepositoryKind,
    metric_kind: &str,
    ns: &str,
    name: &str,
    spec: &RepositoryMaintenanceSpec,
    cluster: Option<&str>,
    managed_exists: bool,
) -> MaintenanceCoverage
where
    K: Resource<DynamicType = ()>,
{
    let owner = match owner_ref_for(obj, metric_kind) {
        Ok(owner) => owner,
        Err(e) => {
            tracing::warn!(error = %e, repo = %name, "cannot build owner reference for managed Maintenance");
            return MaintenanceCoverage::ApplyFailed {
                namespace: ns.to_string(),
            };
        }
    };
    let desired = build_managed_maintenance(kind, name, ns, spec, owner, cluster);
    let mapi: Api<Maintenance> = Api::namespaced(ctx.client.clone(), ns);
    coverage_after_apply(apply(&mapi, name, &desired).await, managed_exists, name, ns)
}

/// The coverage an apply of the managed `Maintenance` leaves behind. An apply error is
/// logged here with its full text and never copied into the condition: a log line may
/// differ on every attempt at no cost, but a condition message that changed with each
/// error would rewrite status (and re-fire the Warning) on every reconcile.
fn coverage_after_apply(
    result: Result<Maintenance>,
    managed_exists: bool,
    name: &str,
    ns: &str,
) -> MaintenanceCoverage {
    match result {
        Ok(_) => MaintenanceCoverage::CoveredByManaged,
        // An apply that fails while the managed `Maintenance` ALREADY exists
        // has not un-covered the repo: the CR is right there, owned, holding
        // its lease, running on schedule. Since this now runs on every
        // reconcile, treating a transient apiserver blip as "maintenance is
        // not configured" would flap the condition (and its gauge, and a
        // Warning) on every hiccup. Only report the failure when nothing
        // covers the repo — the state a user actually has to fix.
        Err(e) if managed_exists => {
            tracing::warn!(error = %e, repo = %name, namespace = %ns, "failed to re-apply the managed Maintenance; the existing one stays in place");
            MaintenanceCoverage::CoveredByManaged
        }
        Err(e) => {
            tracing::warn!(error = %e, repo = %name, namespace = %ns, "failed to apply managed Maintenance");
            MaintenanceCoverage::ApplyFailed {
                namespace: ns.to_string(),
            }
        }
    }
}

/// The [`MaintenanceAction::Unmanage`] arm's cleanup: delete the operator-managed
/// `Maintenance` (idempotent; a 404 is success, any other failure is logged).
async fn delete_managed_maintenance(
    ctx: &Context,
    existing: &Maintenance,
    metric_namespace: &str,
    name: &str,
) {
    let mns = existing
        .metadata
        .namespace
        .as_deref()
        .unwrap_or(metric_namespace);
    let mapi: Api<Maintenance> = Api::namespaced(ctx.client.clone(), mns);
    if let Err(e) = mapi.delete(name, &DeleteParams::default()).await
        && !matches!(&e, kube::Error::Api(ae) if ae.code == 404)
    {
        tracing::warn!(error = %e, repo = %name, "failed to delete managed Maintenance");
    }
}

/// Upsert the `MaintenanceConfigured` condition `(status, reason, message)` and
/// patch it onto the repository's status — unless nothing changed.
async fn patch_maintenance_condition<K>(
    api: &Api<K>,
    name: &str,
    existing_conditions: &[Condition],
    (status, reason, message): (bool, &str, &str),
    observed_generation: Option<i64>,
) where
    K: Resource<DynamicType = ()> + DeserializeOwned + Clone + std::fmt::Debug,
{
    let conditions = upsert_condition(
        existing_conditions,
        MAINTENANCE_CONFIGURED_CONDITION,
        status,
        reason,
        message,
        observed_generation,
    );
    // Skip the write when the upsert changed nothing: this runs on EVERY repo
    // reconcile, and an identical re-write would bump `resourceVersion` and
    // re-trigger the repo controller through its own watch (hot-loop). Every `message`
    // above is a pure function of (coverage, kind, name), so a steady state produces a
    // byte-identical condition and this guard always fires.
    if conditions.as_slice() == existing_conditions {
        return;
    }
    if let Err(e) = patch_status(api, name, serde_json::json!({ "conditions": conditions })).await {
        tracing::warn!(error = %e, repo = %name, "failed to patch MaintenanceConfigured condition");
    }
}
