//! `spec.pin` (§13(c)): reconcile kopia-side pin state with the Snapshot's
//! spec once its snapshot exists, and record the pin Job's outcome.

use std::collections::BTreeMap;
use std::time::Duration;

use kube::runtime::controller::Action;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::{Origin, Snapshot};

use kopiur_mover::workspec::{MoverOptions, MoverWorkSpec, Operation, SnapshotPinOp, TargetRef};

use crate::consts::API_VERSION;
use crate::context::Context;
use crate::error::Result;
use crate::io;
use crate::jobs::{self, JobLimits, MoverJobInputs};
use crate::server_access::KopiaWrites;

use super::{
    FoundPinJob, PinAction, TERMINAL_SNAPSHOT_STEADY_REQUEUE, existing_conditions, find_pin_job,
    job_terminal_state, mover_identity, pin_decision, pin_job_may_exist, pin_job_place,
    pin_job_target, repo_job_identity, repository_connect, resolve_identity_for,
    resolve_recipe_cached, run_labels, snapshot_anchor,
};

/// How long a pin that a read-only repository refuses waits. Nothing but an edit of the
/// repository changes it.
const READ_ONLY_PIN_REQUEUE: Duration = Duration::from_secs(600);

/// #689: whether a pin/unpin mover must wait because its repository is
/// suspended (a suspended repository runs no new mover work). Only
/// `Suspended` holds: a not-Ready repository keeps the pre-#689 behavior (the
/// pin Job's own retry covers a transient outage). The pin converges on its
/// own once the repository is unsuspended.
pub(super) async fn pin_held_by_suspended_repository(
    ctx: &Context,
    repo_ref: &kopiur_api::common::RepositoryRef,
    namespace: &str,
    name: &str,
) -> Result<bool> {
    match io::repository_availability_cached(ctx, repo_ref, namespace).await? {
        io::RepositoryAvailability::Suspended => {
            tracing::info!(
                backup = %name,
                repository = %repo_ref.name,
                "holding pin/unpin: repository is suspended (spec.suspend)"
            );
            Ok(true)
        }
        io::RepositoryAvailability::Available | io::RepositoryAvailability::NotReady => Ok(false),
    }
}

/// A read-only repository behind a kopia server: nothing is started, because the server
/// would carry the change out ([`KopiaWrites::RefusedHere`]). Says so on `Pinned`, which
/// keeps the observed state.
async fn hold_pin_read_only(
    backup: &Snapshot,
    api: &Api<Snapshot>,
    name: &str,
    repo_ref: &kopiur_api::common::RepositoryRef,
    observed: Option<bool>,
) -> Result<Action> {
    let message = format!(
        "{} `{}` is mode: ReadOnly, so spec.pin is not applied. Fix: set spec.mode: ReadWrite on \
         it, or change spec.pin back",
        repo_ref.kind.kind_str(),
        repo_ref.name
    );
    io::rewrite_live_conditions(api, name, |live| {
        let next = io::upsert_condition(
            live,
            crate::consts::PINNED_CONDITION,
            observed.unwrap_or(false),
            crate::consts::REPOSITORY_READ_ONLY_REASON,
            &message,
            backup.meta().generation,
        );
        (next != live).then_some(next)
    })
    .await?;
    Ok(Action::requeue(READ_ONLY_PIN_REQUEUE))
}

/// Reconcile kopia's snapshot-pin state with `Snapshot.spec.pin` (ADR-0005 §13(c)),
/// after the snapshot exists. Issues a `SnapshotPin` mover Job only when the desired
/// (`spec.pin`) and observed (`status.pinned`) state differ (the tested
/// [`pin_decision`]); on the Job's terminal success it records the new observed pin
/// state in `status.pinned`. A `NoOp` (or a not-yet-recorded snapshot id) just
/// returns the standard succeeded-snapshot requeue.
pub(super) async fn reconcile_pin(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    // The origin `reconcile_inner` already resolved (always `Scheduled` or
    // `Manual` — the catalog origins return from their pin arms long before
    // this). Threaded through rather than re-resolved so this Job-label stamp
    // can never disagree with the dispatch decision (and never needs a default
    // for an unparseable label, which cannot reach here).
    origin: Origin,
) -> Result<Action> {
    let desired = backup.spec.pin;
    let observed = backup.status.as_ref().and_then(|s| s.pinned);
    let steady = Action::requeue(TERMINAL_SNAPSHOT_STEADY_REQUEUE);
    let action = pin_decision(desired, observed);

    // Cost gate: the common never-pinned Snapshot (spec.pin unset, no pin ever
    // ran) skips the per-pass Job GET entirely. A pin mover may only exist once
    // one was spawned, and spawning durably marks the CR first (the `Pinned`
    // condition, upserted BEFORE the Job is applied) — so this gate can never
    // hide a leftover pin Job, including one from a mid-flight spec toggle
    // back to `pin: false` before the mover finished.
    if action == PinAction::NoOp && !pin_job_may_exist(backup) {
        return Ok(steady);
    }

    if let Some(found) = find_pin_job(ctx, backup, namespace, name).await? {
        return handle_pin_job(backup, ctx, api, name, &found, action).await;
    }
    if action == PinAction::NoOp {
        return Ok(steady);
    }
    // Need the kopia snapshot id to pin/unpin; it's recorded once Succeeded.
    let Some(snapshot_id) = backup
        .status
        .as_ref()
        .and_then(|s| s.snapshot.as_ref())
        .map(|s| s.kopia_snapshot_id.clone())
    else {
        // Not resolved yet (e.g. object-store mover hasn't PATCHed the id) — retry.
        return Ok(Action::requeue(Duration::from_secs(30)));
    };

    // Create the SnapshotPin Job (mirrors the SnapshotDelete one-shot path).
    // Launch-side (pin/unpin spawn), so the store-backed recipe read is safe
    // (audit C7: only the deletion path must stay on the live original).
    let (config, effective_repo, repo) = resolve_recipe_cached(ctx, backup, namespace).await?;
    // The child's effective repository (pin-aware — a pinned child of a
    // multi-repo policy pins/unpins in ITS repository).
    let repo_ref = &effective_repo;
    if pin_held_by_suspended_repository(ctx, repo_ref, namespace, name).await? {
        return Ok(Action::requeue(Duration::from_secs(60)));
    }
    let route = repo.route()?;
    match KopiaWrites::in_repository(&route, repo.mode) {
        KopiaWrites::UpToKopia => {}
        KopiaWrites::RefusedHere => {
            return hold_pin_read_only(backup, api, name, repo_ref, observed).await;
        }
    }
    let identity = mover_identity(resolve_identity_for(
        &config,
        namespace,
        &repo,
        backup.spec.source.as_ref(),
    )?);
    let owner = io::owner_ref_for(backup, "Snapshot")?;
    // A pin reads only the repository, so under `execution.mode: Central` its
    // Job runs in the operator namespace and the credentials stay there.
    let (site, job_ns, job_name) = pin_job_place(ctx, &repo, namespace, name)?;
    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        &job_ns,
        &io::CredsPrefix::snapshot_pin(name),
        &owner,
        &repo,
        site.projects_credentials(
            config
                .spec
                .credential_projection
                .as_ref()
                .is_some_and(|p| p.enabled),
        ),
        repo_ref.kind.kind_str(),
        &repo_ref.name,
    )
    .await?;
    if creds.projected > 0 {
        ctx.metrics.inc_secrets_projected(&job_ns, creds.projected);
    }
    let creds_secrets = io::repo_creds(creds.names, &route.credentials());
    let work_spec = MoverWorkSpec {
        version: 1,
        operation: Operation::SnapshotPin(SnapshotPinOp {
            snapshot_id: snapshot_id.clone(),
            pin: matches!(action, PinAction::Pin),
            // kopia rewrites the manifest id on (un)pin; the mover re-resolves
            // the live id by these anchors and re-stamps status.snapshot.
            anchor: snapshot_anchor(backup),
        }),
        identity,
        repository: repository_connect(&repo)?,
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "Snapshot".to_string(),
            name: name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: io::throttle_spec(repo.mover_defaults.as_ref()),
    };
    let mut labels = run_labels(&config, origin);
    labels.insert(
        "kopiur.home-operations.com/op".to_string(),
        "snapshot-pin".to_string(),
    );
    // Stamp the direction the Job APPLIES, so its terminal state is later
    // reconciled by what it did — not by whatever spec.pin says at that moment.
    let pin_target = matches!(action, PinAction::Pin);
    let annotations = BTreeMap::from([(
        crate::consts::PIN_TARGET_ANNOTATION.to_string(),
        pin_target.to_string(),
    )]);
    let repo_volume = io::filesystem_repo_volume(
        &repo.backend,
        kopiur_mover::workspec::RepositoryAccess::ReadWrite,
    );
    let resolved_mover = kopiur_api::common::resolve_mover(
        repo.mover_defaults.as_ref(),
        None,
        None,
        None,
        None,
        None,
    );
    let limits = JobLimits {
        ttl_seconds_after_finished: resolved_mover.ttl_seconds_after_finished,
        ..JobLimits::default()
    };
    let mover_identity = repo_job_identity(ctx, &site, namespace, &repo).await?;
    mover_identity.decorate_labels(&mut labels);
    let inputs = MoverJobInputs {
        name: &job_name,
        namespace: &job_ns,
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
        source_volume: None,
        repo_volume,
        creds_secrets,
        result_configmap: None,
        service_account: mover_identity.service_account.as_deref(),
        passthrough_env: ctx.mover_env_passthrough.clone(),
        extra_env: Vec::new(),
        annotations,
        cache_volume: Default::default(),
        scratch_volume: None,
        readiness_exec: None,
    };
    let mut job = jobs::build_job(&inputs)?;
    match &site {
        io::RepoJobSite::InNamespace => {}
        // No owner reference can cross namespaces: the Snapshot's UID label
        // stands in for it, and the Snapshot's finalizer deletes the Job.
        io::RepoJobSite::Central { .. } => io::mark_central(
            &mut job.metadata,
            namespace,
            name,
            &backup.uid().unwrap_or_default(),
        ),
    }
    // Durably mark "a pin mover exists" BEFORE the Job lands (the `Pinned`
    // condition is the gate that decides whether steady passes look for one) —
    // a crash between the two leaves only a spurious per-pass GET, never an
    // unobserved Job.
    let conditions = io::upsert_condition_status(
        &fresh_conditions(api, name, backup).await,
        crate::consts::PINNED_CONDITION,
        "Unknown",
        "PinJobRunning",
        "a SnapshotPin mover Job is applying spec.pin",
        backup.meta().generation,
    );
    io::patch_status(api, name, serde_json::json!({ "conditions": conditions })).await?;
    io::apply_mover_objects(&ctx.client, &job_ns, &job_name, None, &job).await?;
    tracing::info!(backup = %name, %snapshot_id, ?action, "created SnapshotPin Job");
    Ok(Action::requeue(Duration::from_secs(15)))
}

/// The freshest `status.conditions` for `name`, falling back to the cached
/// copy. The pin paths rewrite the whole conditions array (status writes are
/// JSON merge patches), so basing the upsert on the live object — not the
/// reflector cache — shrinks the window where a just-written condition from a
/// concurrent reconcile pass would be clobbered.
pub(super) async fn fresh_conditions(
    api: &Api<Snapshot>,
    name: &str,
    backup: &Snapshot,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    match api.get_opt(name).await {
        Ok(Some(latest)) => latest.status.map(|s| s.conditions).unwrap_or_default(),
        _ => existing_conditions(backup),
    }
}

/// Whether a FAILED pin Job's direction is still what the current decision
/// wants — if not (the spec toggled past it, or nothing is wanted anymore) the
/// stale Job is consumed instead of kept as a retry-backoff marker. Pure so
/// the direction-vs-decision matrix is unit-tested.
pub(super) fn pin_job_still_wanted(target: Option<bool>, action: PinAction) -> bool {
    match (target, action) {
        (Some(t), PinAction::Pin) => t,
        (Some(t), PinAction::Unpin) => !t,
        // Legacy direction-less Job: assume it was this action's attempt.
        (None, PinAction::Pin | PinAction::Unpin) => true,
        (_, PinAction::NoOp) => false,
    }
}

/// The requeue after consuming a leftover pin Job: near-immediate when a pin
/// action is still pending (the spawn path runs next pass), steady otherwise.
pub(super) fn post_pin_consume_action(action: PinAction) -> Action {
    match action {
        PinAction::NoOp => Action::requeue(TERMINAL_SNAPSHOT_STEADY_REQUEUE),
        PinAction::Pin | PinAction::Unpin => Action::requeue(Duration::from_secs(5)),
    }
}

/// Reconcile an EXISTING `{name}-pin` Job against the desired/observed pin
/// state. The Job carries the direction it applied ([`pin_job_target`]), so a
/// terminal Job is consumed by what it DID — never by what `spec.pin` happens
/// to say now. That closes both silent-divergence shapes: a stale succeeded
/// Job can't satisfy the opposite toggle, and a pin that completed after a
/// mid-flight spec flip is still recorded (the next pass then spawns the
/// corrective mover).
pub(super) async fn handle_pin_job(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    name: &str,
    found: &FoundPinJob,
    action: PinAction,
) -> Result<Action> {
    let observed = backup.status.as_ref().and_then(|s| s.pinned);
    let job = &found.job;
    let target = pin_job_target(job);
    match job_terminal_state(job) {
        // Still running — wait, whatever the current decision is (a mid-flight
        // toggle is reconciled from the terminal outcome, below).
        None => Ok(Action::requeue(Duration::from_secs(15))),
        Some(true) => match target {
            // The mover applied `t` and status doesn't say so yet: record the
            // kopia truth (even if spec.pin has since flipped — the next pass
            // recomputes the decision from the accurate observed state and
            // spawns the corrective mover). The Job is consumed on a LATER
            // pass, once this write is visible in the cache — deleting it here
            // would race the reflector (the deletion event can re-reconcile
            // against a stale `status.pinned` and respawn a spurious mover).
            Some(t) if observed != Some(t) => {
                record_pin_outcome(backup, api, name, t).await?;
                Ok(Action::requeue(Duration::from_secs(5)))
            }
            // Outcome already recorded (or a legacy direction-less Job whose
            // result can't be attributed): consume it so it can never satisfy
            // a future toggle, then act on the (now accurate) decision.
            _ => {
                found.consume(&ctx.client).await?;
                Ok(post_pin_consume_action(action))
            }
        },
        Some(false) => {
            // The mover failed: kopia's pin state is unchanged (= `observed`).
            // A failed Job whose direction is still wanted stays until its TTL
            // — it keeps the pod logs AND is the natural retry backoff (the
            // TTL reap re-enters the spawn path; deleting it now would respawn
            // immediately on the deletion event, hot-looping a persistent
            // failure). A STALE failed Job (direction no longer wanted, or
            // nothing wanted at all) is consumed instead so it can't block —
            // or mis-satisfy — a future toggle.
            if !pin_job_still_wanted(target, action) {
                found.consume(&ctx.client).await?;
                return Ok(post_pin_consume_action(action));
            }
            let conditions = io::upsert_condition(
                &fresh_conditions(api, name, backup).await,
                crate::consts::PINNED_CONDITION,
                observed.unwrap_or(false),
                crate::consts::PIN_JOB_FAILED_REASON,
                "the SnapshotPin mover Job failed; see the Job/pod logs",
                backup.meta().generation,
            );
            io::patch_status(api, name, serde_json::json!({ "conditions": conditions })).await?;
            tracing::warn!(backup = %name, "snapshot pin Job failed; backing off");
            Ok(Action::requeue(Duration::from_secs(120)))
        }
    }
}

/// Record a pin mover's applied state (`status.pinned` + the `Pinned`
/// condition) — the kopia truth, independent of the currently-desired spec.
pub(super) async fn record_pin_outcome(
    backup: &Snapshot,
    api: &Api<Snapshot>,
    name: &str,
    pinned: bool,
) -> Result<()> {
    let conditions = io::upsert_condition(
        &fresh_conditions(api, name, backup).await,
        crate::consts::PINNED_CONDITION,
        pinned,
        "PinReconciled",
        "the SnapshotPin mover Job ran",
        backup.meta().generation,
    );
    io::patch_status(
        api,
        name,
        serde_json::json!({ "pinned": pinned, "conditions": conditions }),
    )
    .await?;
    tracing::info!(backup = %name, pin = pinned, "snapshot pin recorded");
    Ok(())
}
