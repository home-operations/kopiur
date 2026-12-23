//! Building, applying and observing ONE restore mover Job.
//!
//! [`run_restore_mover`] is the single dispatch point for the direct path and
//! for every populator claim. Its pre-launch steps run in a fixed order, one
//! submodule each: the repository and run identity ([`identity`]), the
//! securityContext resolve + #464 heal + privileged gate ([`security`]), the
//! credential Secrets ([`creds`]), and the work spec + Job assembly ([`spec`]).

use super::*;

mod creds;
mod identity;
mod security;
mod spec;

#[cfg(test)]
pub(super) use spec::{restore_cache_claim, restore_flags, restore_paths};

/// What ONE restore mover dispatch is filling, and how it reports.
///
/// A struct rather than four more positional parameters because the WRITTEN
/// destination and `source_target` are DIFFERENT PVCs on the populator path
/// (the prime is written; the CLAIMANT is what the per-PVC kopia source path is
/// derived from, #443) and swapping them silently restores the wrong volume.
pub(super) struct RestoreDispatch<'a> {
    /// Where the mover puts the bytes: a PVC mounted read-write at `/restore`
    /// (the direct target, or a populator prime), or a command's stdin.
    pub(super) destination: RestoreDestination<'a>,
    /// The PVC whose DATA this is. Same as the destination PVC for a direct
    /// restore; the claiming PVC (never the prime) for a populator. The per-PVC
    /// source path and the recorded-identity catalog row are both keyed off it.
    /// `None` for a stream destination, which fills no volume and therefore has
    /// no per-PVC derivation — its path is the policy's own `/stream/<fileName>`.
    pub(super) source_target: Option<kopiur_api::snapshot::PvcTargetRef>,
    /// The `status.claims.<key>` the mover nests its status writes under;
    /// `None` keeps the classic top-level shape (direct restores).
    pub(super) claim_key: Option<&'a str>,
    /// Whether this Job's name is re-used across runs.
    pub(super) job_reuse: JobNameReuse,
    /// Where the mover Job runs. Only a populator claim, which writes a prime
    /// PVC the operator itself created, may run in the operator namespace. A
    /// direct target names a PVC of the Restore's own namespace, so it is
    /// ALWAYS in-namespace, whatever `status.execution` says: the pin outlives
    /// a spec edit, and a `pvcRef` resolved against the operator namespace
    /// would let a tenant name any PVC there.
    pub(super) site: io::RestoreSite,
    /// The resolution IN EFFECT for this dispatch — just resolved on this pass
    /// (not yet visible on the `Restore` object in hand) or the stored pin; a
    /// claim's own `status.claims.<pvc>.resolved`. Feeds the stale-id heal
    /// anchor ([`anchor::restore_source_anchor`]).
    pub(super) pinned: Option<&'a ResolvedRestore>,
}

impl<'a> RestoreDispatch<'a> {
    /// The PVC this dispatch WRITES into, or `None` for a stream destination.
    /// Reads at each call site as "this step needs a PVC" rather than
    /// re-matching the destination enum.
    fn pvc(&self) -> Option<&'a str> {
        self.destination.pvc()
    }
}

/// Observed state of a restore mover Job, returned by [`run_restore_mover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MoverOutcome {
    /// Not yet terminal. `created` is `true` only on the reconcile that applied it.
    Running { created: bool },
    /// Completed; `duration_secs` from its start/completion times.
    Succeeded { duration_secs: Option<i64> },
    /// Terminal failure (the mover Job reported failure). Carries what the
    /// retry decision needs to know about THAT Job (#813).
    Failed {
        /// `metadata.uid` of the failed Job, so one failure is counted once.
        job_uid: Option<String>,
        /// How many of its pods failed (`status.failed`).
        pod_attempts: Option<i32>,
    },
    /// The mover pod can't START past the pod-startup deadline (impossible
    /// securityContext, bad image, unschedulable); the helper reaped the Job. `message`
    /// is the ready-to-surface explanation.
    Wedged { message: String },
}

/// Where a direct restore writes: a mounted PVC, or a command's stdin in a
/// running Pod. Borrowed and exhaustive, so a new [`RestoreTarget`] variant must
/// decide how the mover Job is shaped before it compiles.
#[derive(Debug, Clone, Copy)]
pub(super) enum RestoreDestination<'a> {
    /// The classic path: the mover mounts this PVC read-write at `/restore` and
    /// kopia writes the snapshot's files into it.
    Pvc(&'a str),
    /// The stream path: the mover reads ONE virtual file out of the snapshot and
    /// pipes it into a command's stdin. No volume is mounted, so none of the
    /// PVC-shaped machinery (colocation, target-PVC securityContext assessment)
    /// applies.
    Stream(&'a kopiur_api::restore::StreamExecTarget),
}

/// [`RestoreDestination`] with the PVC name OWNED.
///
/// `RestoreDestination::Pvc` borrows a `&str`, which cannot be produced inside
/// the same `match` that awaits `ensure_restore_target_pvc` and then outlive it.
/// This carries the `String` so `drive_direct_restore` resolves its target in ONE
/// exhaustive match over [`kopiur_api::restore::RestoreTarget`] and converts once,
/// instead of matching twice with a `_` in the target position — which is how the
/// "a new variant cannot compile until every handler accounts for it" property
/// gets lost in practice.
pub(super) enum DirectDestination<'a> {
    /// The PVC the mover writes into, owned.
    Pvc(String),
    /// The stream consumer, borrowed from the `Restore` spec (which outlives us).
    Stream(&'a kopiur_api::restore::StreamExecTarget),
}

impl<'a> DirectDestination<'a> {
    /// The borrowing form. Total and exhaustive — no unreachable arm to get wrong.
    pub(super) fn borrowed(&'a self) -> RestoreDestination<'a> {
        match self {
            DirectDestination::Pvc(name) => RestoreDestination::Pvc(name),
            DirectDestination::Stream(t) => RestoreDestination::Stream(t),
        }
    }
}

impl<'a> RestoreDestination<'a> {
    /// The target PVC name, or `None` for a stream destination. Used by the
    /// PVC-only steps so each reads as "this step needs a PVC" rather than
    /// re-matching the enum.
    fn pvc(&self) -> Option<&'a str> {
        match self {
            RestoreDestination::Pvc(name) => Some(name),
            RestoreDestination::Stream(_) => None,
        }
    }
}

/// The borrowed inputs every pre-launch step of [`run_restore_mover`] reads,
/// bundled so each step takes one context instead of a long positional list.
struct Launch<'a> {
    ctx: &'a Context,
    restore: &'a Restore,
    api: &'a Api<Restore>,
    /// The Restore's own namespace: status, Events, workload lookups and the
    /// namespace opt-ins are read here.
    namespace: &'a str,
    /// Where the mover Job, its pods, its credentials and its cache live: the
    /// Restore's namespace, or the operator namespace for a central populator
    /// restore.
    mover_ns: &'a str,
    /// The Restore's name. Status patches and the work-spec `target_ref`
    /// reference the Restore itself; the Job/ConfigMap/cache are named after
    /// `job_name` instead.
    name: &'a str,
    /// The Job this dispatch applies: [`direct_restore_job_name`] (the Restore
    /// name, bounded to 57) for a direct restore, the claim's populate Job for
    /// a populator.
    job_name: &'a str,
    selection: &'a RestoreSelection,
    dispatch: &'a RestoreDispatch<'a>,
}

/// Park the Restore at `Pending` on the registered structural `gate`, upserted
/// onto `existing` (the caller picks the base: the reconcile-start copy, or a
/// LIVE re-read where the #464 heal may have just rewritten the array).
async fn park_pending_on_gate(
    l: &Launch<'_>,
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
    gate: &kopiur_api::gates::StructuralGate,
    msg: &str,
) -> Result<()> {
    let conditions = io::upsert_gate(existing, gate, msg, l.restore.metadata.generation);
    io::patch_status(
        l.api,
        l.name,
        serde_json::json!({ "phase": "Pending", "conditions": conditions }),
    )
    .await?;
    Ok(())
}

/// The reconcile-start copy of the Restore's conditions.
fn stored_conditions(
    restore: &Restore,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    restore
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default()
}

/// Build + apply the restore mover Job named `job_name` (writing `selection` into
/// `target_pvc`, mounted read-write at `/restore`) and report its [`MoverOutcome`].
/// Idempotent: an existing Job is tracked to terminal, never re-applied. The caller
/// owns the status/phase writes. `selection` is a concrete id (anchor-healed) or an
/// in-Job selector the mover resolves.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_restore_mover(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    job_name: &str,
    selection: &RestoreSelection,
    dispatch: &RestoreDispatch<'_>,
) -> Result<MoverOutcome> {
    // Where the mover Job, its pods, its credentials and its cache live: the
    // Restore's namespace, or the operator namespace for a central populator
    // restore. `namespace` stays the Restore's own throughout.
    let site = &dispatch.site;
    let mover_ns = site.namespace(namespace);
    if let Some(outcome) =
        existing_mover_outcome(ctx, restore, api, mover_ns, job_name, dispatch).await?
    {
        return Ok(outcome);
    }

    // Status patches and the work-spec `target_ref` reference the Restore itself; the
    // Job/ConfigMap/cache are named after `job_name` (`<restore>-populate` for the
    // populator path) so the two paths never collide.
    let restore_name = restore.name_any();
    let name = restore_name.as_str();
    let launch = Launch {
        ctx,
        restore,
        api,
        namespace,
        mover_ns,
        name,
        job_name,
        selection,
        dispatch,
    };

    let repo = identity::resolve_repository(&launch).await?;

    // Repository mover-Job pool RESERVATION.
    //
    // Placed HERE — right after the repository resolves (the first point the
    // pool key and the caps are even known) and BEFORE `ensure_mover_identity`
    // mints anything — so the reservation covers the WHOLE window between this
    // decision and `apply_mover_objects` far below.
    //
    // `slot` lives to the end of this function; every exit that created no
    // Job — the `?`s, the early returns, an unwinding panic — releases it
    // exactly once, and `created()` below keeps it for the Job once applied.
    // See [`reserve_restore_slot`] for why it is unconditional.
    // A central mover loads the repository's credential Secrets, and mounts a
    // filesystem repository's PVC, from the operator namespace BY NAME. Only a
    // ClusterRepository may supply those names: a namespaced Repository is
    // tenant-authored, and the pin outlives an edit of the Restore's repository.
    if let Some(msg) = io::central_repository_refusal(site, repo.kind, "Restore", name) {
        return Err(Error::Validation(msg));
    }
    let slot = reserve_restore_slot(ctx, &repo, mover_ns, job_name).await?;

    let mover_identity = identity::ensure_run_identity(&launch, &repo).await?;
    let resolved_mover = security::admit_mover_security(&launch, &repo).await?;
    let owner = io::owner_ref_for(restore, "Restore")?;
    let creds_secrets = creds::resolve_restore_creds(&launch, &repo, &owner).await?;
    let job = spec::build_restore_job(
        &launch,
        &repo,
        &resolved_mover,
        &mover_identity,
        owner,
        creds_secrets,
    )
    .await?;
    io::apply_mover_objects(&ctx.client, mover_ns, job_name, None, &job).await?;
    // The Job exists: its slot stays reserved until a LIST shows it.
    if let Some(slot) = &slot {
        slot.created();
    }
    let source_label = match selection {
        RestoreSelection::Snapshot(id) => format!("snapshot {id}"),
        RestoreSelection::Resolve(sel) => {
            format!("resolve {}@{}", sel.username, sel.hostname)
        }
    };
    tracing::info!(restore = %name, job = %job_name, source = %source_label, "created restore mover Job");
    // The Job is new; the CALLER writes the matching status (direct: MoverJobCreated;
    // populator: PopulatingPrimePvc) so each path keeps its own phase discipline.
    Ok(MoverOutcome::Running { created: true })
}

/// Track the restore mover Job named `job_name` when it already exists:
/// `Some` with its outcome (classified by [`observe_restore_mover`]), or `None`
/// when no Job of that name exists yet and the caller must build one.
async fn existing_mover_outcome(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    mover_ns: &str,
    job_name: &str,
    dispatch: &RestoreDispatch<'_>,
) -> Result<Option<MoverOutcome>> {
    use k8s_openapi::api::batch::v1::Job;
    let restore_uid = restore.uid().unwrap_or_default();
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), mover_ns);
    let Some(job) = job_api.get_opt(job_name).await? else {
        return Ok(None);
    };
    // Central and in-namespace Jobs share the operator namespace, so a Job
    // of this name can be another run's. Reading it as this restore's would
    // report that run's outcome as a finished restore.
    if dispatch.site.is_foreign(&job.metadata, &restore_uid) {
        return Err(Error::MissingDependency(io::name_conflict_message(
            "Job", mover_ns, job_name,
        )));
    }
    // A Job being DELETED is not THIS run's outcome — but only where the Job name is
    // re-used across runs, which since #443 is ONLY a claim adopted from a pre-fan-out
    // status (the shared `<restore>-populate`). There, a reaped-then-immediately-
    // re-populated claim could read the outgoing Job's terminal `Succeeded` as its own
    // and rebind a still-empty prime. Wait for the delete to land, then create a fresh Job.
    //
    // Every other dispatch is `Fresh` — a direct restore is one-shot, and a fanned-out
    // populate is named after the CLAIMANT's uid — so a terminating Job there IS this
    // run's Job (typically TTL-reaped after succeeding), and ignoring its terminal state
    // would drop the outcome and re-run a full restore over a target PVC the workload may
    // already be writing to. Exhaustive, so a third naming scheme must decide this.
    let outgoing = match dispatch.job_reuse {
        JobNameReuse::LegacyShared => job.metadata.deletion_timestamp.is_some(),
        JobNameReuse::Fresh => false,
    };
    if outgoing {
        return Ok(Some(MoverOutcome::Running { created: false }));
    }
    io::clear_stale_mover_permitted_in_flight(api, restore).await;
    observe_restore_mover(ctx, restore, mover_ns, job_name, &job)
        .await
        .map(Some)
}

/// Classify an EXISTING restore mover Job into a [`MoverOutcome`], tearing
/// down a wedged mover. Split from [`run_restore_mover`] so both stay under
/// the complexity ratchet.
async fn observe_restore_mover(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    job_name: &str,
    job: &k8s_openapi::api::batch::v1::Job,
) -> Result<MoverOutcome> {
    Ok(match crate::snapshot::job_terminal_state(job) {
        Some(true) => MoverOutcome::Succeeded {
            duration_secs: restore_job_duration_seconds(job),
        },
        Some(false) => MoverOutcome::Failed {
            job_uid: job.metadata.uid.clone(),
            pod_attempts: job.status.as_ref().and_then(|s| s.failed),
        },
        // A mover that can't START (impossible securityContext, bad image,
        // unschedulable) never terminates, so backoffLimit never trips — fail fast
        // past the pod-startup deadline instead of hanging to the 48h backstop.
        None => {
            let grace = kopiur_api::common::pod_startup_deadline_seconds(
                restore.spec.failure_policy.as_ref(),
            );
            if let io::WedgedVerdict::Wedged { reason, message } =
                io::wedged_pod_verdict(&ctx.client, namespace, job_name, grace).await?
            {
                // Reap the wedged Job (cascade) so the kubelet stops retrying.
                // BEST-EFFORT: an error must not abort before
                // `MoverOutcome::Wedged` reaches the caller — the Restore would
                // stay un-Failed and the retry would spawn a fresh wedged
                // mover, cycling instead of failing fast.
                let job_api: Api<k8s_openapi::api::batch::v1::Job> =
                    Api::namespaced(ctx.client.clone(), namespace);
                let _ = job_api
                    .delete(job_name, &kube::api::DeleteParams::background())
                    .await;
                MoverOutcome::Wedged {
                    message: crate::snapshot::wedged_pod_message(&reason, &message, grace),
                }
            } else {
                MoverOutcome::Running { created: false }
            }
        }
    })
}

/// Map an absent restore TARGET PVC (seen while resolving mover co-location)
/// to its per-caller error (#382 M5 mapping table): the claim was ensured
/// moments earlier by this very reconcile — or is a user `pvcRef` that may
/// still be provisioning — so a 404 is a race and stays a transient
/// [`Error::MissingDependency`] retry. The Restore deliberately gets NO
/// gate/deadline machinery here.
pub(super) fn restore_target_pvc_race_error(pvc_ns: &str, pvc_name: &str) -> Error {
    Error::MissingDependency(format!(
        "restore target PVC `{pvc_ns}/{pvc_name}` not found yet (likely still \
         provisioning); retrying"
    ))
}

/// Take this restore's slot in the repository's mover-Job pool, for the whole
/// window between the launch decision and the Job's creation.
///
/// **Unconditional by construction.** A restore is a recovery in progress, so it
/// is admitted at and over every cap: there is no verdict here, no
/// `RepositorySlotAvailable` condition, no Event, and no requeue. That is a TYPE
/// property, not a runtime one — [`crate::pool::reserve_slot`] hands back the
/// guard directly, so this path never holds a value with a `Park` variant it
/// would have to dispose of via `unreachable!()` or a `_ =>`.
///
/// **What "never parked" does NOT mean is "never counted".** A restore that took
/// no reservation was invisible between its own admission and its Job appearing
/// in a LIST, and a `Snapshot` reconciling in that window read spare capacity and
/// launched beside it — two movers on a `maxConcurrentJobs: 1` repository. The
/// reservation makes the in-flight restore visible to concurrent admissions, so
/// it DISPLACES routine work (as documented) from the decision onward rather than
/// only once its Job exists.
///
/// `job_name` MUST be the name of the Job this dispatch actually applies — the
/// direct restore's ([`direct_restore_job_name`], the bounded Restore name) or
/// the populator's (`{restore}-populate`).
/// [`run_restore_mover`] threads ONE binding into both this call and
/// `apply_mover_objects`, which is what keeps the reservation matchable by the
/// ledger's observed-Job sweep; a second spelling could drift and leave a
/// reservation only the guard's `Drop` clears.
///
/// The pool key is the RESOLVED repository identity, for the same reason the
/// Job's pool label is: a restore often carries no `spec.repository` at all (it
/// derives one from a `Snapshot` or a policy), so the resolution is the only ref
/// guaranteed to be normalized — and a denormalized one would silently split the
/// repository's pool in two.
///
/// `Ok(None)` means the UNCAPPED default: no LIST, no lock, no ledger entry. It
/// never means "this restore was held".
pub(super) async fn reserve_restore_slot(
    ctx: &Context,
    repo: &ResolvedRepository,
    namespace: &str,
    job_name: &str,
) -> Result<Option<crate::pool::AdmissionGuard>> {
    crate::pool::reserve_slot(
        ctx,
        &crate::naming::repo_label(&repo.repository_ref()),
        &crate::pool::job_key(namespace, job_name),
        crate::pool::PoolCaps {
            repo: kopiur_api::consts::effective_max_concurrent_jobs(repo.concurrency.as_ref()),
            global: ctx.max_concurrent_jobs,
        },
    )
    .await
}
