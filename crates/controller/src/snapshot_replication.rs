//! The `SnapshotReplication` reconciler (issue #368) — logical (snapshot-level)
//! replication between two repository CRs via `kopia snapshot migrate`.
//!
//! Mirrors the `RepositoryReplication` scheduler (`crate::repository_replication`):
//! the controller is the *scheduler*. Each reconcile it decides whether a
//! replication is due (croner + deterministic jitter via
//! [`crate::snapshot_schedule::cron_spec_slot`], seeded by the CR UID), gates on BOTH
//! repositories being Ready (source and destination are real repository CRs
//! here, unlike blob replication's inline destination backend), on the
//! destination being writable, and on the runtime identity-overlap check, then
//! spawns at most one per-slot owned mover Job and tracks it to terminal. The
//! mover PATCHes `.status` (phase, `lastReplicated`, `lastRun`) and reconciles
//! the dest-side copy `Snapshot` CRs.
//!
//! Hardening matches replication/maintenance: per-slot deterministic Job names,
//! single-flight via a label selector, a requeue cap, and transition-guarded
//! status. Two extras live in the idle (not-due) arm: the cross-namespace
//! discovered-duplicate reap for `ClusterRepository` destinations (plan A6 —
//! the namespaced mover cannot delete a duplicate that materialized in another
//! namespace), and the projected-credentials reap (no live copy of either
//! repository's Secrets lingers between runs).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::api::{DeleteParams, ListParams};
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::common::{
    CronSpec, Encryption, PhaseLabel, ReplicationManualRunStatus, RepositoryKind, RepositoryRef,
};
use kopiur_api::snapshot::{Origin, Snapshot};
use kopiur_api::snapshot_replication::{IdentityMatcher, PolicyCopyMode, Pruning};
use kopiur_api::{SnapshotPolicy, SnapshotReplication, SnapshotReplicationPhase, validate};
use kopiur_mover::workspec::{
    IdentityMatcherSpec, MirrorSourcePruningSpec, MoverOptions, MoverWorkSpec, NoPruningSpec,
    Operation, PolicyCopyModeSpec, PruningSpec, ReplicationRepositoryRef, ReplicationRetentionSpec,
    ReplicationSourceRef, ResolvedIdentity, SnapshotReplicateOp, TargetRef,
};

use crate::consts::{
    API_VERSION, COMPONENT_LABEL, ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL,
    SNAPSHOT_REPLICATION_COMPONENT, SNAPSHOT_REPLICATION_INSTANCE_LABEL,
    SNAPSHOT_REPLICATION_SLOT_ANNOTATION,
};
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self, JobLimits, MoverJobInputs, VolumeMountSpec};
use crate::metrics::{ReplicationKind, ReplicationRunTrigger};
use crate::naming::suffixed_job_name;
use crate::replication_run::{
    ExtraCondition, Pass, REQUEUE_NOT_READY, ReplicationCr, ReplicationDriver, RunObservation,
    drive_schedule, heal_resumed_phase, observe_and_count_runs, observe_held_manual_run,
    patch_ready_if_changed, replication_repository_hold, run_job_annotations, suspended,
    unreadable_phase,
};
use crate::snapshot::backend_to_repository_connect;

/// How long a finished snapshot-replication Job lingers before TTL-reaping.
const SNAPSHOT_REPLICATION_JOB_TTL_SECS: i64 = 3600;
/// This reconciler's discriminant for the plumbing shared with
/// `RepositoryReplication` (Job labels, manual Job names, metric labels).
const KIND: ReplicationKind = ReplicationKind::Snapshot;

/// Condition reporting the runtime identity-overlap check: `True` when a
/// destination-side `SnapshotPolicy` writes directly under an identity this
/// replication's selection would also copy into (replicated copies and direct
/// backups would interleave in one kopia identity's history). Warn-only unless
/// `pruning: mirrorSource` — that combination is the data-loss hazard the
/// reconcile STALLS on instead ([`REPLICATION_IDENTITY_OVERLAP_REASON`]).
const IDENTITY_OVERLAP_CONDITION: &str = "IdentityOverlap";
/// `reason` for [`IDENTITY_OVERLAP_CONDITION`] = `True`.
const IDENTITY_OVERLAP_REASON: &str = "DestinationPolicyIdentityOverlap";
/// `reason` for [`IDENTITY_OVERLAP_CONDITION`] = `False` (the consistent state).
const NO_IDENTITY_OVERLAP_REASON: &str = "NoOverlap";
/// `Ready`-stalled reason when `pruning: mirrorSource` meets an overlap — the
/// run is SKIPPED until the selection or the destination policy changes.
const REPLICATION_IDENTITY_OVERLAP_REASON: &str = "ReplicationIdentityOverlap";

/// Reconcile a `SnapshotReplication`.
#[tracing::instrument(skip(repl, ctx), fields(kind = "SnapshotReplication", namespace = %repl.namespace().unwrap_or_default(), name = %repl.name_any()))]
pub async fn reconcile(
    repl: std::sync::Arc<SnapshotReplication>,
    ctx: std::sync::Arc<Context>,
) -> Result<Action> {
    let start = std::time::Instant::now();
    let result = reconcile_inner(&repl, &ctx).await;
    ctx.metrics
        .record_reconcile("SnapshotReplication", start.elapsed().as_secs_f64());
    result
}

async fn reconcile_inner(repl: &SnapshotReplication, ctx: &Context) -> Result<Action> {
    // Defensive re-validation (one validator, two callers).
    let errs = validate::validate_snapshot_replication(&repl.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }

    let namespace = repl
        .namespace()
        .ok_or_else(|| Error::Invariant("SnapshotReplication has no namespace".into()))?;
    let name = repl.name_any();
    let api: Api<SnapshotReplication> = Api::namespaced(ctx.client.clone(), &namespace);
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), &namespace);

    // Version skew: a phase written by a NEWER kopiur. Two facts shape what this
    // warning is for, and neither is the prompt-overwrite story the other
    // drivers have (see `io::warn_unreadable_phase`):
    //
    // - Nothing below READS `status.phase` — no branch, no gate, no dedupe — so
    //   an unreadable value changes no behavior: the replication keeps running
    //   its schedule normally.
    // - Nothing below promptly rewrites it either. Only the suspended path and
    //   the failure paths (a failed Job, or an idle pass carrying a stall from
    //   a requested run) pass a phase at all (and both go through
    //   `patch_ready_if_changed`, which short-circuits when nothing it writes
    //   changed); the waiting, healthy-idle and in-flight paths pass
    //   `phase: None` or do not patch, and the terminal `Succeeded`/`Failed` stamp comes from the mover
    //   at the END of a run. So the value PERSISTS — potentially a whole
    //   schedule interval, until the next run stamps over it.
    //
    // Which is exactly why the warn is unconditional and repeats on every pass
    // (every 30s while a Job is in flight, otherwise up to the requeue cap): the
    // log is the only place this skew surfaces, so it has to keep surfacing
    // until the operator upgrade finishes.
    if let Some(label) = unreadable_phase(repl) {
        io::warn_unreadable_phase("SnapshotReplication", &namespace, &name, label);
    }

    // Count any terminal run this reconciler has not counted yet, and learn the
    // single-flight answer from the same LIST. FIRST, before every gate: a run
    // that finished just before the CR was suspended (or before an endpoint
    // went un-Ready) must still be counted, and the early returns below would
    // otherwise skip it until its Job TTL-reaped uncounted.
    let observed = observe_and_count_runs(ctx, &job_api, KIND, &name).await?;

    // A suspended replication is skipped (surface phase + Ready=Reconciling).
    if repl.spec.suspend {
        observe_held_manual_run(&api, &job_api, repl, &namespace, &name).await?;
        return suspended(&api, repl, &namespace, &name).await;
    }
    heal_resumed_phase(&api, repl, &name, observed.has_active).await?;

    // Both endpoints are real repository CRs — resolve them (backend, encryption,
    // moverDefaults, CA bundles), source first for message determinism.
    // Launch-side (migrate Job inputs) — store-backed point reads (#382 M2).
    // Tenancy (#677) on BOTH ends, before any work: admission defers the
    // allowedNamespaces gate when a ClusterRepository did not exist yet. A
    // missing/refused end is reported on `Ready` before the error propagates.
    let resolved = resolve_endpoints(ctx, repl, &namespace).await;
    let (source, dest) = match resolved {
        Ok(pair) => pair,
        Err(e) => {
            report_unresolved_endpoint(&api, &name, repl, &e).await?;
            return Err(e);
        }
    };

    // Gate on BOTH repositories being Ready — an object-store repo must be
    // bootstrapped before `kopia snapshot migrate` can reach it. DISTINCT
    // reasons so `kubectl describe` names which end is holding the run.
    // #689: a SUSPENDED endpoint (either end) holds the run under
    // `RepositorySuspended`, naming which repository is suspended.
    if let Some((reason, message)) = endpoint_hold(ctx, repl, &namespace).await? {
        patch_ready_if_changed(
            &api,
            &name,
            repl,
            io::ReadyOutcome::Reconciling,
            reason,
            &message,
            None,
            None,
        )
        .await?;
        observe_held_manual_run(&api, &job_api, repl, &namespace, &name).await?;
        return Ok(Action::requeue(REQUEUE_NOT_READY));
    }

    // A read-only destination can never take migrated snapshots: stalled until
    // the destination's `spec.mode` changes (spec-shaped, not transient).
    if !dest.mode.allows_writes() {
        patch_ready_if_changed(
            &api,
            &name,
            repl,
            io::ReadyOutcome::Stalled,
            "DestinationReadOnly",
            "destination repository is ReadOnly. Fix: set its spec.mode to ReadWrite, or \
             point destinationRef at another repository",
            None,
            None,
        )
        .await?;
        return Ok(Action::requeue(REQUEUE_NOT_READY));
    }

    // Runtime identity-overlap check (the webhook's admission-time sibling can
    // be raced by later policy edits — this is the standing backstop).
    let overlap = destination_identity_overlap(ctx, repl, &namespace).await?;
    if let OverlapVerdict::Stall { identities } = &overlap {
        patch_ready_if_changed(
            &api,
            &name,
            repl,
            io::ReadyOutcome::Stalled,
            REPLICATION_IDENTITY_OVERLAP_REASON,
            &format!(
                "pruning: mirrorSource would delete backups a destination SnapshotPolicy writes \
                 to the same identities ({}). Fix: exclude them in spec.selection, change the \
                 destination policy's identity, or turn off mirrorSource",
                identity_sample(identities)
            ),
            None,
            Some(&overlap_condition(&overlap)),
        )
        .await?;
        return Ok(Action::requeue(REQUEUE_NOT_READY));
    }

    let driver = SrDriver {
        source: &source,
        dest: &dest,
        overlap: &overlap,
    };
    let (api, job_api, namespace, name) = (&api, &job_api, namespace.as_str(), name.as_str());
    let pass = Pass {
        ctx,
        repl,
        api,
        job_api,
        namespace,
        name,
        driver: &driver,
        observed,
    };
    drive_schedule(&pass).await
}

/// The first endpoint (source, then destination) whose repository holds the
/// run, as the `(reason, message)` to report — `None` when both are available.
/// DISTINCT not-Ready reasons per end so `kubectl describe` names which end is
/// holding the run; a suspended end reports `RepositorySuspended` (#689).
async fn endpoint_hold(
    ctx: &Context,
    repl: &SnapshotReplication,
    namespace: &str,
) -> Result<Option<(&'static str, String)>> {
    let endpoints = [
        (
            &repl.spec.source_ref,
            (
                "WaitingForSourceRepository",
                "source repository is not Ready; deferring replication",
            ),
        ),
        (
            &repl.spec.destination_ref,
            (
                "WaitingForDestinationRepository",
                "destination repository is not Ready; deferring replication",
            ),
        ),
    ];
    for (rref, not_ready) in endpoints {
        let availability = io::repository_availability_cached(ctx, rref, namespace).await?;
        if let Some(hold) = replication_repository_hold(availability, not_ready, rref, namespace) {
            return Ok(Some(hold));
        }
    }
    Ok(None)
}

/// Resolve BOTH endpoint repositories for this run, source first for message
/// determinism: the controller-side tenancy gate ([`io::ensure_consumer_tenancy`],
/// #677 — admission defers it when a ClusterRepository did not exist yet) and the
/// store-backed point read (#382 M2) for each.
async fn resolve_endpoints(
    ctx: &Context,
    repl: &SnapshotReplication,
    namespace: &str,
) -> Result<(ResolvedRepository, ResolvedRepository)> {
    let mut out = Vec::with_capacity(2);
    for rref in [&repl.spec.source_ref, &repl.spec.destination_ref] {
        io::ensure_consumer_tenancy(ctx, rref, namespace).await?;
        out.push(io::resolve_repository_ref_cached(ctx, rref, namespace).await?);
    }
    let dest = out
        .pop()
        .ok_or_else(|| Error::Invariant("no destination resolved".into()))?;
    let source = out
        .pop()
        .ok_or_else(|| Error::Invariant("no source resolved".into()))?;
    Ok((source, dest))
}

/// Surface an endpoint that is missing or refused on `Ready` (issue #677), so the
/// hold is visible on the object rather than only in an Event. Other errors are
/// left to the error policy.
async fn report_unresolved_endpoint(
    api: &Api<SnapshotReplication>,
    name: &str,
    repl: &SnapshotReplication,
    err: &Error,
) -> Result<()> {
    let Some((reason, message)) = io::unresolved_repository_report(err, "endpoint repository")
    else {
        return Ok(());
    };
    patch_ready_if_changed(
        api,
        name,
        repl,
        io::ReadyOutcome::Reconciling,
        reason,
        &message,
        None,
        None,
    )
    .await
}

// --- identity-overlap runtime check (issue #368, plan A7) --------------------

/// The runtime identity-overlap verdict. Pure so the decision is unit-tested;
/// the shared matching kernel is
/// [`kopiur_api::validate::replication_identity_overlap`] — the SAME function
/// the admission webhook evaluates, so what admission warned about and what the
/// reconcile stalls on cannot fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlapVerdict {
    /// No destination-side policy identity is selected by this replication.
    None,
    /// Overlap exists; the run proceeds with a warning condition.
    Warn {
        /// The overlapping identities (`username@hostname:path`), sorted.
        identities: Vec<String>,
    },
    /// Overlap exists AND `pruning: mirrorSource` — the run is skipped
    /// (`Ready` stalled) until the conflict is resolved.
    Stall {
        /// The overlapping identities (`username@hostname:path`), sorted.
        identities: Vec<String>,
    },
}

/// **Pure.** Evaluate the overlap between this replication's selection and the
/// destination-side policies' resolved identities, escalating to
/// [`OverlapVerdict::Stall`] under `pruning: mirrorSource` (the data-loss
/// combination: a bulk source-side vanish would cascade into identities the
/// destination does not merely mirror).
pub fn overlap_verdict(
    include: &[IdentityMatcher],
    exclude: &[IdentityMatcher],
    dest_policy_identities: &[kopiur_api::common::ResolvedIdentity],
    mirror_source: bool,
) -> OverlapVerdict {
    let identities =
        validate::replication_identity_overlap(include, exclude, dest_policy_identities);
    match (identities.is_empty(), mirror_source) {
        (true, _) => OverlapVerdict::None,
        (false, true) => OverlapVerdict::Stall { identities },
        (false, false) => OverlapVerdict::Warn { identities },
    }
}

/// **Pure.** The kopia identities a destination-side `SnapshotPolicy` writes
/// directly, from its live `status.resolved`: the resolved
/// `username@hostname` crossed with each resolved source's path (a policy with
/// no expanded sources yet contributes its identity as-is). A policy with no
/// resolved identity contributes nothing — it has never resolved, so there is
/// nothing on the destination to collide with yet.
pub fn policy_resolved_identities(
    policy: &SnapshotPolicy,
) -> Vec<kopiur_api::common::ResolvedIdentity> {
    let Some(resolved) = policy.status.as_ref().and_then(|s| s.resolved.as_ref()) else {
        return Vec::new();
    };
    let Some(id) = resolved.identity.as_ref() else {
        return Vec::new();
    };
    if resolved.sources.is_empty() {
        return vec![id.clone()];
    }
    resolved
        .sources
        .iter()
        .map(|s| kopiur_api::common::ResolvedIdentity {
            username: id.username.clone(),
            hostname: id.hostname.clone(),
            source_path: s.source_path.clone().or_else(|| id.source_path.clone()),
        })
        .collect()
}

/// **Pure.** Whether a `SnapshotPolicy`'s `spec.repository` targets this
/// replication's destination repository (borrowing the same ref matchers the
/// watch mappers use, so "targets" cannot mean two different things).
pub(crate) fn policy_targets_destination(
    policy: &SnapshotPolicy,
    dest_ref: &RepositoryRef,
    srepl_ns: &str,
) -> bool {
    // Any-of over every ref the policy names (tolerant iterator): a
    // multi-repo policy targets the destination when ANY ref matches.
    match dest_ref.kind {
        RepositoryKind::Repository => {
            let repo_ns = dest_ref.namespace.as_deref().unwrap_or(srepl_ns);
            kopiur_api::repository_refs(&policy.spec).any(|r| {
                crate::watch::ref_targets_repository(
                    r,
                    policy.namespace().as_deref(),
                    repo_ns,
                    &dest_ref.name,
                )
            })
        }
        RepositoryKind::ClusterRepository => kopiur_api::repository_refs(&policy.spec)
            .any(|r| crate::watch::ref_targets_cluster(r, &dest_ref.name)),
    }
}

/// List the destination-side policies and evaluate the overlap verdict. One
/// scope-appropriate LIST per pass — policies referencing the destination may
/// live in any namespace (cross-namespace refs are legal), so this cannot be a
/// single-namespace list in cluster scope.
async fn destination_identity_overlap(
    ctx: &Context,
    repl: &SnapshotReplication,
    namespace: &str,
) -> Result<OverlapVerdict> {
    let api: Api<SnapshotPolicy> = crate::controllers::scoped_api(&ctx.client, &ctx.watch_scope);
    let policies = api.list(&ListParams::default()).await?;
    let identities: Vec<kopiur_api::common::ResolvedIdentity> = policies
        .items
        .iter()
        .filter(|p| policy_targets_destination(p, &repl.spec.destination_ref, namespace))
        .flat_map(policy_resolved_identities)
        .collect();
    let (include, exclude) = selection_matchers(repl);
    Ok(overlap_verdict(
        include,
        exclude,
        &identities,
        mirror_source_pruning(repl),
    ))
}

/// The replication's include/exclude matcher slices (absent selection = both empty).
fn selection_matchers(repl: &SnapshotReplication) -> (&[IdentityMatcher], &[IdentityMatcher]) {
    match repl
        .spec
        .selection
        .as_ref()
        .and_then(|s| s.identities.as_ref())
    {
        Some(ids) => (ids.include.as_slice(), ids.exclude.as_slice()),
        None => (&[], &[]),
    }
}

/// Whether `spec.pruning` is the `mirrorSource` mode (exhaustive over [`Pruning`]).
fn mirror_source_pruning(repl: &SnapshotReplication) -> bool {
    match repl.spec.pruning.as_ref() {
        Some(Pruning::MirrorSource(_)) => true,
        Some(Pruning::None(_) | Pruning::Retention(_)) | None => false,
    }
}

/// A capped, deterministic identity list for condition messages.
fn identity_sample(identities: &[String]) -> String {
    const CAP: usize = 5;
    let mut out = identities
        .iter()
        .take(CAP)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if identities.len() > CAP {
        out.push_str(&format!(" (+{} more)", identities.len() - CAP));
    }
    out
}

// --- idle-arm heals ----------------------------------------------------------

/// The not-due heal pass: the ClusterRepository-destination duplicate reap and
/// the between-runs projected-credentials reap. Best-effort where safe;
/// propagates only the single-flight LIST error (the caller must not treat a
/// blind pass as settled).
async fn idle_heal(
    ctx: &Context,
    repl: &SnapshotReplication,
    observed: RunObservation,
    namespace: &str,
    name: &str,
    dest: &ResolvedRepository,
) -> Result<()> {
    // Cross-namespace discovered duplicates exist only for a ClusterRepository
    // destination: a namespaced Repository's rows all live where the mover runs
    // (the mover already reaps those same-namespace).
    if matches!(
        repl.spec.destination_ref.kind,
        RepositoryKind::ClusterRepository
    ) {
        reap_cross_namespace_duplicates(ctx, name, &dest.owner_ref.uid).await;
    }
    // Projected credential copies are only needed while a mover Job can load
    // them via `envFrom`; reap them between runs so no live copy of either
    // repository's Secrets lingers (they are re-projected at the next spawn).
    // Gated on no active Job — reaping under an Active Job would strand a
    // retry pod in `CreateContainerConfigError` (the #103-class hazard). The
    // answer comes from this reconcile's single Job LIST: this is the idle arm,
    // so nothing has been spawned since it was taken.
    if projection_enabled(repl) && !observed.has_active {
        reap_srepl_projections(ctx, repl, namespace, name).await;
    }
    Ok(())
}

/// Whether this CR opted into credential projection.
fn projection_enabled(repl: &SnapshotReplication) -> bool {
    repl.spec
        .credential_projection
        .as_ref()
        .is_some_and(|c| c.enabled)
}

/// Best-effort reap of both credential-projection prefixes (`-srepl-src` /
/// `-srepl-dst`). Infallible: cleanup must never fail a reconcile.
async fn reap_srepl_projections(
    ctx: &Context,
    repl: &SnapshotReplication,
    namespace: &str,
    cr_name: &str,
) {
    use k8s_openapi::api::core::v1::Secret;
    let Some(uid) = repl.uid() else {
        return;
    };
    let secrets: Api<Secret> = Api::namespaced(ctx.client.clone(), namespace);
    let mut deleted = 0usize;
    for prefix in [
        io::CredsPrefix::snapshot_replication_src(cr_name),
        io::CredsPrefix::snapshot_replication_dst(cr_name),
    ] {
        let outcome = io::reap_projection(&secrets, &prefix, &uid, namespace, "run finished").await;
        deleted += outcome.deleted;
    }
    if deleted > 0 {
        ctx.metrics
            .inc_creds_secrets_reaped("terminal", deleted as u64);
    }
}

/// The reap-relevant view of one dest-repository catalog row (a `Snapshot` CR
/// carrying the destination repo's uid label). Pure data so the match decision
/// is unit-tested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateRow {
    /// The CR's namespace (a duplicate may live anywhere for a ClusterRepository).
    pub namespace: String,
    /// The CR name.
    pub name: String,
    /// `origin` LABEL, parsed totally ([`Origin::parse`] — unknown values are `None`).
    pub label_origin: Option<Origin>,
    /// `status.origin` — the controller-written provenance for the row itself.
    pub status_origin: Option<Origin>,
    /// The `snapshot-id` LABEL value.
    pub snapshot_id_label: Option<String>,
    /// `status.snapshot.kopiaSnapshotID` — the controller/mover-written
    /// provenance that CONFIRMS the label (labels alone are forgeable).
    pub status_snapshot_id: Option<String>,
}

/// **Pure.** The discovered duplicates to delete: a `discovered` row whose
/// snapshot-id label matches a `replicated` row's label AND that replicated
/// row's `status.snapshot.kopiaSnapshotID` CONFIRMS its label — status
/// provenance is the gate; a label anyone can stamp is not. The discovered
/// side's own status provenance must agree too (a mid-write row whose status
/// has not landed is conservatively spared). Unknown/absent origins are never
/// touched. Returns `(namespace, name)` pairs, in row order.
pub fn discovered_duplicate_names(rows: &[DuplicateRow]) -> Vec<(String, String)> {
    use std::collections::BTreeSet;
    let confirmed: BTreeSet<&str> = rows
        .iter()
        .filter(|r| {
            matches!(r.label_origin, Some(Origin::Replicated))
                && matches!(r.status_origin, Some(Origin::Replicated))
        })
        .filter_map(|r| {
            let label = r.snapshot_id_label.as_deref()?;
            (r.status_snapshot_id.as_deref() == Some(label)).then_some(label)
        })
        .collect();
    rows.iter()
        .filter(|r| {
            matches!(r.label_origin, Some(Origin::Discovered))
                && matches!(r.status_origin, Some(Origin::Discovered))
        })
        .filter(|r| {
            r.snapshot_id_label
                .as_deref()
                .is_some_and(|id| confirmed.contains(id))
        })
        .map(|r| (r.namespace.clone(), r.name.clone()))
        .collect()
}

/// Project a `Snapshot` CR into its [`DuplicateRow`].
fn duplicate_row(s: &Snapshot) -> DuplicateRow {
    let labels = s.labels();
    let status = s.status.as_ref();
    DuplicateRow {
        namespace: s.namespace().unwrap_or_default(),
        name: s.name_any(),
        label_origin: labels.get(ORIGIN_LABEL).and_then(|v| Origin::parse(v)),
        status_origin: status.and_then(|st| st.origin),
        snapshot_id_label: labels.get(SNAPSHOT_ID_LABEL).cloned(),
        status_snapshot_id: status
            .and_then(|st| st.snapshot.as_ref())
            .map(|i| i.kopia_snapshot_id.clone()),
    }
}

/// Reap discovered duplicates of confirmed replicated rows across ALL
/// namespaces (a `ClusterRepository` destination places discovered rows by
/// hostname, possibly outside the namespace the mover can delete in — plan A6).
/// Reads the shared `Snapshot` reflector, never an `Api::list` per pass, and
/// SKIPS entirely while that cache is cold (fail-safe: never delete off a
/// possibly-stale view). Deleting a discovered row never deletes kopia data
/// (discovered rows are forced `deletionPolicy: Retain`). Best-effort per row.
async fn reap_cross_namespace_duplicates(ctx: &Context, name: &str, dest_uid: &str) {
    use std::sync::atomic::Ordering;
    let Some(store) = ctx.snapshot_store.get() else {
        return;
    };
    if !ctx.snapshot_synced.load(Ordering::Acquire) {
        return;
    }
    let rows: Vec<DuplicateRow> = store
        .state()
        .iter()
        .filter(|s| s.labels().get(REPOSITORY_UID_LABEL).map(String::as_str) == Some(dest_uid))
        .map(|s| duplicate_row(s))
        .collect();
    for (ns, dup) in discovered_duplicate_names(&rows) {
        let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &ns);
        match api.delete(&dup, &DeleteParams::default()).await {
            Ok(_) => tracing::info!(
                replication = %name,
                snapshot = %format!("{ns}/{dup}"),
                "deleted cross-namespace discovered duplicate of a replicated copy"
            ),
            Err(kube::Error::Api(e)) if e.code == 404 || e.code == 409 => {}
            Err(e) => tracing::warn!(
                replication = %name,
                snapshot = %format!("{ns}/{dup}"),
                error = %e,
                "could not delete cross-namespace duplicate (will retry)"
            ),
        }
    }
}

// --- Job spawn ---------------------------------------------------------------

/// Build + apply the per-slot snapshot-replication mover Job.
#[allow(clippy::too_many_arguments)]
async fn spawn_snapshot_replication_job(
    ctx: &Context,
    namespace: &str,
    cr_name: &str,
    job_name: &str,
    repl: &SnapshotReplication,
    source: &ResolvedRepository,
    dest: &ResolvedRepository,
    slot: DateTime<Utc>,
    trigger: ReplicationRunTrigger,
) -> Result<()> {
    // Defensive re-check of the admission rule: two different refs must not
    // resolve to one storage target. Admission skips it when either repository
    // did not exist yet at apply time (#677), so the live pair is checked here.
    if !kopiur_api::validate::replication_destination_differs(&source.backend, &dest.backend) {
        let label = |r: &RepositoryRef| match r.namespace.as_deref() {
            Some(ns) if !ns.is_empty() => format!("{} {ns}/{}", r.kind.kind_str(), r.name),
            _ => format!("{} {}", r.kind.kind_str(), r.name),
        };
        return Err(Error::Validation(
            kopiur_api::ValidationError::SnapshotReplicationSameStorage {
                source_ref: label(&repl.spec.source_ref),
                destination_ref: label(&repl.spec.destination_ref),
                backend: dest.backend.kind_str().to_string(),
            }
            .to_string(),
        ));
    }
    // Defensive re-check of the admission rule (one validator, two callers): a
    // same-kind static/workload-identity auth mix would leak the static side's
    // env into the workload-identity side's ambient credential chain.
    if let Err(e) = kopiur_api::validate::validate_replication_auth(
        &source.backend,
        &dest.backend,
        kopiur_api::validate::AuthPairKind::Replication,
    ) {
        return Err(Error::Validation(e.to_string()));
    }
    // Two distinct fs repos sharing one in-pod path would render an invalid
    // pod (two volumeMounts at a single mountPath). The webhook denies this at
    // admission; this is the defensive backstop for stored/skew CRs.
    if let Some(path) =
        kopiur_api::validate::replication_filesystem_mount_collision(&source.backend, &dest.backend)
    {
        return Err(Error::Validation(
            kopiur_api::ValidationError::ReplicationMountPathCollision { path }.to_string(),
        ));
    }
    let work_spec = build_snapshot_replication_work_spec(repl, source, dest, namespace, cr_name)?;

    let mut labels = BTreeMap::new();
    labels.insert(
        COMPONENT_LABEL.to_string(),
        SNAPSHOT_REPLICATION_COMPONENT.to_string(),
    );
    labels.insert(
        SNAPSHOT_REPLICATION_INSTANCE_LABEL.to_string(),
        cr_name.to_string(),
    );
    // Pool membership, on the SOURCE repository: `kopia snapshot migrate` reads
    // the source and writes the destination from ONE pod, and a Job carries one
    // pool label, so the source — the side whose read load the cap exists to
    // bound — is the one that owns this run. Keyed off the RESOLVED source
    // identity so a `sourceRef` written without a namespace still lands in that
    // repository's pool rather than a pool of its own.
    labels.extend(crate::pool::repo_pool_label(
        crate::pool::MoverJobKind::SnapshotReplication,
        &source.repository_ref(),
    ));
    // The slot the run covers, plus WHAT asked for it — the Job outlives the
    // reconcile that made it, and the trigger has to survive with it for the
    // outcome metric to attribute cron vs manual.
    let annotations = run_job_annotations(SNAPSHOT_REPLICATION_SLOT_ANNOTATION, slot, trigger);

    // One migrate pod touches BOTH backends. It runs under the DEDICATED
    // snapshot-replication mover SA/role: this mover creates and deletes
    // Snapshot CRs, verbs the generic mover SA must never hold.
    let mover_identity = io::ensure_snapshot_replication_mover_identity(
        &ctx.client,
        namespace,
        &[&source.backend, &dest.backend],
        &ctx.mover_clusterrole,
        ctx.mover_role_kind.as_str(),
    )
    .await?;
    mover_identity.decorate_labels(&mut labels);

    let (creds_secrets, extra_env) =
        resolve_srepl_creds(ctx, namespace, cr_name, repl, source, dest).await?;

    // A filesystem SOURCE repo needs its volume mounted — READ-ONLY: a
    // replication never writes to its source (migrate opens it read-only; the
    // persisted config/credentials live on the cache emptyDir, not the repo).
    let repo_volume =
        io::filesystem_repo_mount_source(&source.backend).map(|mount_source| VolumeMountSpec {
            source: mount_source,
            mount_path: io::filesystem_repo_path(&source.backend).unwrap_or_default(),
            // Derived from the access the mover CONNECTS the source with, never
            // a literal: a read-only mount under a read-write connect fails reads
            // once kopia auto-compacts manifests (see `RepositoryAccess`).
            read_only: kopiur_mover::workspec::SnapshotReplicateOp::SOURCE_ACCESS
                .mounts_read_only(),
        });
    // A filesystem DESTINATION needs its volume mounted read-write — `kopia
    // snapshot migrate` writes the copies into it. Carried in the
    // `source_volume` slot (the Job builder just turns it into a pod
    // volume/mount at the destination's path; the mount-path-collision guard —
    // webhook deny + the spawn-time backstop above — keeps the two paths
    // distinct, so the mounts never fight). Object-store destinations reach
    // the backend over the network.
    let dest_volume =
        io::filesystem_repo_mount_source(&dest.backend).map(|mount_source| VolumeMountSpec {
            source: mount_source,
            mount_path: io::filesystem_repo_path(&dest.backend).unwrap_or_default(),
            read_only: false,
        });
    let owner = io::owner_ref_for(repl, "SnapshotReplication")?;

    let resolved_mover = kopiur_api::common::resolve_mover(
        source.mover_defaults.as_ref(),
        repl.spec
            .mover
            .as_ref()
            .and_then(|m| m.security_context.as_ref()),
        repl.spec
            .mover
            .as_ref()
            .and_then(|m| m.pod_security_context.as_ref()),
        repl.spec.mover.as_ref().and_then(|m| m.resources.as_ref()),
        repl.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
        repl.spec
            .mover
            .as_ref()
            .and_then(|m| m.ttl_seconds_after_finished),
    );
    let limits = JobLimits {
        ttl_seconds_after_finished: resolved_mover
            .ttl_seconds_after_finished
            .or(Some(SNAPSHOT_REPLICATION_JOB_TTL_SECS)),
        ..JobLimits::default()
    };

    let inputs = MoverJobInputs {
        name: job_name,
        namespace,
        owner,
        work_spec: &work_spec,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        limits,
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        // moverDefaults.podLabels/podAnnotations, applied to EVERY mover pod
        // (podLabels also to the Job; podAnnotations pod-only).
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels,
        source_volume: dest_volume,
        repo_volume,
        creds_secrets,
        result_configmap: None,
        service_account: mover_identity.service_account.as_deref(),
        passthrough_env: ctx.mover_env_passthrough.clone(),
        extra_env,
        annotations,
        // #707 review: the resolved per-run cache volume (see `replication_cache`).
        cache_volume: crate::cache::replication_cache(
            resolved_mover.cache.as_ref(),
            SNAPSHOT_REPLICATION_KOPIA_CACHES,
        )?
        .0,
        scratch_volume: None,
        readiness_exec: None,
    };
    let job = jobs::build_job(&inputs)?;
    io::apply_mover_objects(&ctx.client, namespace, job_name, None, &job).await?;
    Ok(())
}

/// Resolve BOTH repositories' mover credentials (projecting when opted-in),
/// verify presence, and assemble the Job's `envFrom` set plus the destination
/// password `extra_env`.
async fn resolve_srepl_creds(
    ctx: &Context,
    namespace: &str,
    cr_name: &str,
    repl: &SnapshotReplication,
    source: &ResolvedRepository,
    dest: &ResolvedRepository,
) -> Result<(
    Vec<jobs::CredsEnvFrom>,
    Vec<k8s_openapi::api::core::v1::EnvVar>,
)> {
    let owner = io::owner_ref_for(repl, "SnapshotReplication")?;
    let consumer_enabled = projection_enabled(repl);
    let src_creds = io::resolve_mover_creds_for(
        &ctx.client,
        namespace,
        &io::CredsPrefix::snapshot_replication_src(cr_name),
        &owner,
        source,
        consumer_enabled,
        io::repo_kind_str(repl.spec.source_ref.kind),
        &repl.spec.source_ref.name,
    )
    .await?;
    let dst_creds = io::resolve_mover_creds_for(
        &ctx.client,
        namespace,
        &io::CredsPrefix::snapshot_replication_dst(cr_name),
        &owner,
        dest,
        consumer_enabled,
        io::repo_kind_str(repl.spec.destination_ref.kind),
        &repl.spec.destination_ref.name,
    )
    .await?;
    let projected = src_creds.projected + dst_creds.projected;
    if projected > 0 {
        ctx.metrics.inc_secrets_projected(namespace, projected);
    }
    // Belt-and-braces: verify the RESOLVED names (verbatim or projected) exist
    // in the Job's namespace before launching a Job that would otherwise hang
    // on a missing-Secret `envFrom`.
    for (creds, repo_ref, repo) in [
        (&src_creds, &repl.spec.source_ref, source),
        (&dst_creds, &repl.spec.destination_ref, dest),
    ] {
        let creds_ctx = io::CredsContext {
            secret_names: &creds.names,
            repo_kind: io::repo_kind_str(repo_ref.kind),
            repo_name: &repo_ref.name,
            repo_secret_namespace: repo.encryption.password_secret_ref.namespace.as_deref(),
        };
        io::ensure_creds_present(&ctx.client, namespace, &creds_ctx).await?;
    }
    // The destination's kopia password rides a dedicated env var
    // (`KOPIUR_DEST_KOPIA_PASSWORD`) via valueFrom on the RESOLVED Secret —
    // when projection renamed the Secret, the projected copy's name.
    let (pw_name, pw_key) = dest_password_ref(&dst_creds.names, &dest.encryption)?;
    let extra_env = vec![dest_password_env(&pw_name, &pw_key)];
    Ok((
        snapshot_replication_creds_env_from(src_creds.names, &source.encryption, dst_creds.names),
        extra_env,
    ))
}

/// Assemble the mover's `envFrom` credential set: the SOURCE repository's
/// Secrets verbatim (kopia reads the plain names at connect), plus EVERY
/// destination Secret under the
/// [`DEST_ENV_PREFIX`](kopiur_api::creds::DEST_ENV_PREFIX) so its keys can't
/// collide with the source's identically named ones. The destination entries
/// are appended WITHOUT deduping against the source: a Secret referenced by
/// both sides is loaded twice — once plain for the source, once prefixed for
/// the destination — because kopia reads the two copies under different
/// env-var names (the `RepositoryReplication` loaded-twice contract, #200).
fn snapshot_replication_creds_env_from(
    source_names: Vec<String>,
    source_encryption: &Encryption,
    dest_names: Vec<String>,
) -> Vec<jobs::CredsEnvFrom> {
    let mut creds = io::repo_creds(source_names, source_encryption);
    creds.extend(
        dest_names
            .into_iter()
            .map(|n| jobs::CredsEnvFrom::prefixed(n, kopiur_api::creds::DEST_ENV_PREFIX)),
    );
    creds
}

/// **Pure.** The `(name, key)` of the destination password Secret AS THE JOB
/// LOADS IT: `resolved_names[0]` — [`io::mover_creds_secret_refs`] yields the
/// encryption-password ref FIRST (order-stable, pinned by its tests) and
/// `resolve_mover_creds` preserves ref order, so index 0 is the password
/// Secret's resolved name, which is the PROJECTED copy's name whenever
/// projection renamed it (the copy carries the same keys verbatim). The key is
/// the spec's `passwordSecretRef.key`, defaulting to
/// [`io::DEFAULT_PASSWORD_KEY`].
fn dest_password_ref(
    resolved_names: &[String],
    encryption: &Encryption,
) -> Result<(String, String)> {
    let name = resolved_names.first().cloned().ok_or_else(|| {
        Error::Invariant("no destination credential Secret was resolved (a kopiur bug)".into())
    })?;
    let key = encryption
        .password_secret_ref
        .key
        .clone()
        .unwrap_or_else(|| io::DEFAULT_PASSWORD_KEY.to_string());
    Ok((name, key))
}

/// **Pure.** The `KOPIUR_DEST_KOPIA_PASSWORD` Job env var: a
/// `valueFrom.secretKeyRef` on the resolved destination password Secret, so
/// the plaintext never rides the Job spec.
fn dest_password_env(name: &str, key: &str) -> k8s_openapi::api::core::v1::EnvVar {
    use k8s_openapi::api::core::v1::{EnvVar, EnvVarSource, SecretKeySelector};
    EnvVar {
        name: kopiur_api::creds::DEST_KOPIA_PASSWORD_ENV.to_string(),
        value: None,
        value_from: Some(EnvVarSource {
            secret_key_ref: Some(SecretKeySelector {
                name: name.to_string(),
                key: key.to_string(),
                optional: Some(false),
            }),
            ..Default::default()
        }),
    }
}

/// Build the snapshot-replication mover work spec. Pure (no IO) so the
/// spec → op mapping is unit-testable: connect to the SOURCE repository,
/// migrate the selection into the destination.
pub fn build_snapshot_replication_work_spec(
    repl: &SnapshotReplication,
    source: &ResolvedRepository,
    dest: &ResolvedRepository,
    namespace: &str,
    cr_name: &str,
) -> Result<MoverWorkSpec> {
    let selection = repl.spec.selection.as_ref();
    let (include, exclude) = selection_matchers(repl);
    let migrate = repl.spec.migrate.clone().unwrap_or_default();
    // `snapshot migrate` has no speed flags: each side's cap must ride its own
    // kopia connection, so resolve TWO specs — the source's from the source
    // repository's `moverDefaults` and the destination's from the destination's,
    // each overlaid field-wise by that side of `spec.migrate.throttle`.
    let migrate_throttle = migrate.throttle.as_ref();
    let source_throttle = io::merged_throttle(
        source.mover_defaults.as_ref(),
        migrate_throttle.and_then(|t| t.source.as_ref()),
    );
    let destination_throttle = io::merged_throttle(
        dest.mover_defaults.as_ref(),
        migrate_throttle.and_then(|t| t.destination.as_ref()),
    );
    // #707 review: honor `mover.cache` (over the source repository's
    // `moverDefaults.cache`). TWO kopia caches share the volume — source and
    // destination are both connected — so each gets half.
    let (_, cache) = crate::cache::replication_cache(
        crate::cache::effective_cache(
            source,
            repl.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
        )
        .as_ref(),
        SNAPSHOT_REPLICATION_KOPIA_CACHES,
    )?;
    Ok(MoverWorkSpec {
        version: 1,
        operation: Operation::SnapshotReplicate(SnapshotReplicateOp {
            destination: backend_to_repository_connect(&dest.backend, dest.ca_bundle_pem.clone()),
            destination_repository: ReplicationRepositoryRef {
                kind: io::repo_kind_str(repl.spec.destination_ref.kind).to_string(),
                name: repl.spec.destination_ref.name.clone(),
                namespace: dest.repo_namespace.clone(),
                uid: dest.owner_ref.uid.clone(),
            },
            source_repository: ReplicationSourceRef {
                kind: io::repo_kind_str(repl.spec.source_ref.kind).to_string(),
                name: repl.spec.source_ref.name.clone(),
                namespace: source.repo_namespace.clone(),
            },
            include: include.iter().map(matcher_spec).collect(),
            exclude: exclude.iter().map(matcher_spec).collect(),
            latest_only: selection.map(|s| s.latest_only).unwrap_or(false),
            parallel: migrate.parallel,
            policies: policy_copy_mode_spec(migrate.policies),
            pruning: pruning_spec(repl.spec.pruning.as_ref()),
            destination_throttle,
        }),
        // Replication does not snapshot; a stable sentinel identity (like
        // maintenance / blob replication).
        identity: ResolvedIdentity {
            username: "kopiur-snapshot-replication".to_string(),
            hostname: namespace.to_string(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(&source.backend, source.ca_bundle_pem.clone()),
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "SnapshotReplication".to_string(),
            name: cr_name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache,
        throttle: source_throttle,
    })
}

/// A snapshot-replication mover connects BOTH repositories, each keeping its own
/// kopia cache on the one cache volume (`srepl-source-cache` / `srepl-dest-xdg`),
/// so the cache budgets are split between them.
const SNAPSHOT_REPLICATION_KOPIA_CACHES: std::num::NonZeroU32 =
    std::num::NonZeroU32::new(2).unwrap();

/// CRD [`IdentityMatcher`] → wire [`IdentityMatcherSpec`] (a field-for-field
/// mirror; the wire type exists so the mover contract can't drift with CRD
/// refactors).
fn matcher_spec(m: &IdentityMatcher) -> IdentityMatcherSpec {
    IdentityMatcherSpec {
        username: m.username.clone(),
        hostname: m.hostname.clone(),
        source_path: m.source_path.clone(),
    }
}

/// CRD [`PolicyCopyMode`] → wire [`PolicyCopyModeSpec`]. Exhaustive — a new
/// mode cannot compile until mapped.
pub(crate) fn policy_copy_mode_spec(mode: PolicyCopyMode) -> PolicyCopyModeSpec {
    match mode {
        PolicyCopyMode::None => PolicyCopyModeSpec::None,
        PolicyCopyMode::Copy => PolicyCopyModeSpec::Copy,
        PolicyCopyMode::CopyOverwrite => PolicyCopyModeSpec::CopyOverwrite,
    }
}

/// CRD [`Pruning`] → wire [`PruningSpec`]. Exhaustive; absent = never prune.
fn pruning_spec(pruning: Option<&Pruning>) -> PruningSpec {
    match pruning {
        None | Some(Pruning::None(_)) => PruningSpec::None(NoPruningSpec {}),
        Some(Pruning::MirrorSource(_)) => PruningSpec::MirrorSource(MirrorSourcePruningSpec {}),
        Some(Pruning::Retention(r)) => PruningSpec::Retention(ReplicationRetentionSpec {
            keep_latest: r.keep_latest,
            keep_hourly: r.keep_hourly,
            keep_daily: r.keep_daily,
            keep_weekly: r.keep_weekly,
            keep_monthly: r.keep_monthly,
            keep_annual: r.keep_annual,
        }),
    }
}

// --- scheduling kernel (clone of repository_replication's) -------------------

/// Deterministic, ≤52-char, DNS-1123-safe per-slot Job name:
/// `<cr>-srepl-<unix_slot>` (truncate+hash long names, like maintenance).
fn snapshot_replication_job_name(cr: &str, slot: DateTime<Utc>) -> String {
    suffixed_job_name(cr, &format!("-srepl-{}", slot.timestamp()))
}

// --- status writer ------------------------------------------------------------

/// The `IdentityOverlap` condition a verdict writes, riding the same patch as
/// `Ready`. Exhaustive over [`OverlapVerdict`].
fn overlap_condition(v: &OverlapVerdict) -> ExtraCondition {
    let (status, reason, message) = match v {
        OverlapVerdict::None => (
            "False",
            NO_IDENTITY_OVERLAP_REASON,
            "no destination SnapshotPolicy writes to the selected identities".to_string(),
        ),
        OverlapVerdict::Warn { identities } | OverlapVerdict::Stall { identities } => (
            "True",
            IDENTITY_OVERLAP_REASON,
            format!(
                "a destination SnapshotPolicy also writes to identities this replication \
                 copies ({}), so the two will mix in one history. Fix: narrow \
                 spec.selection or change the destination policy's identity",
                identity_sample(identities)
            ),
        ),
    };
    let type_ = IDENTITY_OVERLAP_CONDITION;
    ExtraCondition {
        type_,
        status,
        reason,
        message,
    }
}

impl ReplicationCr for SnapshotReplication {
    type Phase = SnapshotReplicationPhase;
    const KIND: ReplicationKind = KIND;
    const KIND_STR: &'static str = "SnapshotReplication";
    const SUSPENDED: Self::Phase = SnapshotReplicationPhase::Suspended;
    const FAILED: Self::Phase = SnapshotReplicationPhase::Failed;

    fn schedule(&self) -> &CronSpec {
        &self.spec.schedule
    }
    fn spec_suspended(&self) -> bool {
        self.spec.suspend
    }
    fn phase(&self) -> Option<&Self::Phase> {
        self.status.as_ref()?.phase.as_ref()
    }
    fn phase_is_suspended(phase: Option<&Self::Phase>) -> bool {
        match phase {
            Some(SnapshotReplicationPhase::Suspended) => true,
            Some(
                SnapshotReplicationPhase::Pending
                | SnapshotReplicationPhase::Replicating
                | SnapshotReplicationPhase::Succeeded
                | SnapshotReplicationPhase::Failed
                | SnapshotReplicationPhase::Unknown(_),
            )
            | None => false,
        }
    }
    /// Delegated to [`SnapshotReplicationPhase::is_unknown`] (exhaustive, in
    /// `kopiur_api`).
    fn unreadable_phase(&self) -> Option<&str> {
        let phase = self.phase()?;
        phase.is_unknown().then(|| phase.label())
    }
    fn conditions(&self) -> Vec<Condition> {
        self.status
            .as_ref()
            .map(|s| s.conditions.clone())
            .unwrap_or_default()
    }
    fn last_replicated(&self) -> Option<&str> {
        self.status.as_ref()?.last_replicated.as_deref()
    }
    fn manual_run(&self) -> Option<&ReplicationManualRunStatus> {
        self.status.as_ref()?.manual_run.as_ref()
    }
    fn status_value(&self) -> Option<serde_json::Value> {
        serde_json::to_value(self.status.as_ref()?).ok()
    }
    fn extend_ready_status(&self, _status: &mut serde_json::Value) {}
}

/// The `SnapshotReplication` hooks of the shared scheduling pass.
struct SrDriver<'a> {
    source: &'a ResolvedRepository,
    dest: &'a ResolvedRepository,
    /// This pass's destination identity-overlap verdict (never `Stall` here —
    /// that returns before scheduling).
    overlap: &'a OverlapVerdict,
}

impl ReplicationDriver for SrDriver<'_> {
    type Cr = SnapshotReplication;
    const NOUN: &'static str = "snapshot-replication";

    fn source(&self) -> &ResolvedRepository {
        self.source
    }
    fn cron_job_name(name: &str, slot: DateTime<Utc>) -> String {
        snapshot_replication_job_name(name, slot)
    }
    fn extra_condition(&self) -> Option<ExtraCondition> {
        Some(overlap_condition(self.overlap))
    }
    async fn spawn(
        &self,
        pass: &Pass<'_, Self>,
        job_name: &str,
        slot: DateTime<Utc>,
        trigger: ReplicationRunTrigger,
    ) -> Result<()> {
        let (ctx, namespace, name, repl) = (pass.ctx, pass.namespace, pass.name, pass.repl);
        let (source, dest) = (self.source, self.dest);
        spawn_snapshot_replication_job(
            ctx, namespace, name, job_name, repl, source, dest, slot, trigger,
        )
        .await
    }
    /// The Job is terminal, so no pod can still read the projected copies —
    /// reclaim them now rather than only at the next idle (gated like the idle
    /// reap: with projection off nothing was projected under these prefixes).
    /// Then nudge BOTH endpoint repositories to re-verify their backends — both
    /// ends are real repository CRs and either backend may be the failing one.
    async fn after_job_failed(&self, pass: &Pass<'_, Self>) {
        let (ctx, repl, namespace, name) = (pass.ctx, pass.repl, pass.namespace, pass.name);
        if projection_enabled(repl) {
            reap_srepl_projections(ctx, repl, namespace, name).await;
        }
        for (side, rref) in [
            ("source", &repl.spec.source_ref),
            ("destination", &repl.spec.destination_ref),
        ] {
            io::nudge_repository_reverify(ctx, rref, namespace, &format!("{name}/{side}")).await;
        }
    }
    /// The idle heal pass: reap cross-namespace discovered duplicates
    /// (ClusterRepository destinations, A6) and any lingering projected
    /// credential copies.
    async fn on_idle(&self, pass: &Pass<'_, Self>) -> Result<()> {
        let (ctx, repl, observed) = (pass.ctx, pass.repl, pass.observed);
        idle_heal(ctx, repl, observed, pass.namespace, pass.name, self.dest).await
    }
}

/// `error_policy` for the `SnapshotReplication` controller.
pub fn error_policy(
    obj: std::sync::Arc<SnapshotReplication>,
    err: &Error,
    ctx: std::sync::Arc<Context>,
) -> Action {
    error_policy_for("SnapshotReplication", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
mod tests;
