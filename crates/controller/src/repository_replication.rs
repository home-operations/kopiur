//! The `RepositoryReplication` reconciler (ADR-0005 §13(d)).
//!
//! Mirrors the `Maintenance` scheduler (`crate::maintenance`): the controller is the
//! *scheduler*. Each reconcile it decides whether a replication is due (croner +
//! deterministic jitter via [`crate::snapshot_schedule::cron_spec_slot`], seeded by the
//! CR UID), gates on the source repository being Ready, then spawns at most one
//! per-slot owned mover Job (`kopia repository sync-to`) and tracks it to terminal.
//! The mover PATCHes `.status` (phase, `lastReplicated`).
//!
//! Hardening matches maintenance: per-slot deterministic Job names, single-flight via
//! a label selector, a repo-ready gate, a requeue cap, and transition-guarded status.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::common::{CronSpec, PhaseLabel, ReplicationManualRunStatus};
use kopiur_api::{RepositoryReplication, RepositoryReplicationPhase, validate};
use kopiur_mover::workspec::{
    MoverOptions, MoverWorkSpec, Operation, ReplicateOp, ResolvedIdentity, TargetRef,
};

use crate::consts::{
    API_VERSION, COMPONENT_LABEL, REPLICATION_COMPONENT, REPLICATION_INSTANCE_LABEL,
    REPLICATION_SLOT_ANNOTATION,
};
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self, JobLimits, MoverJobInputs, VolumeMountSpec};
use crate::metrics::{ReplicationKind, ReplicationRunTrigger};
use crate::naming::suffixed_job_name;
use crate::replication_run::{
    ExtraCondition, Pass, REQUEUE_NOT_READY, ReplicationCr, ReplicationDriver, drive_schedule,
    heal_resumed_phase, observe_and_count_runs, observe_held_manual_run, patch_ready_if_changed,
    replication_repository_hold, run_job_annotations, suspended, unreadable_phase,
};
use crate::snapshot::backend_to_repository_connect;

/// How long a finished replication Job lingers before TTL-reaping.
const REPLICATION_JOB_TTL_SECS: i64 = 3600;
/// This reconciler's discriminant for the plumbing shared with
/// `SnapshotReplication` (Job labels, manual Job names, metric labels).
const KIND: ReplicationKind = ReplicationKind::Repository;

/// Reconcile a `RepositoryReplication`.
#[tracing::instrument(skip(repl, ctx), fields(kind = "RepositoryReplication", namespace = %repl.namespace().unwrap_or_default(), name = %repl.name_any()))]
pub async fn reconcile(
    repl: std::sync::Arc<RepositoryReplication>,
    ctx: std::sync::Arc<Context>,
) -> Result<Action> {
    let start = std::time::Instant::now();
    let result = reconcile_inner(&repl, &ctx).await;
    ctx.metrics
        .record_reconcile("RepositoryReplication", start.elapsed().as_secs_f64());
    result
}

async fn reconcile_inner(repl: &RepositoryReplication, ctx: &Context) -> Result<Action> {
    // Defensive re-validation (one validator, two callers).
    let errs = validate::validate_repository_replication(&repl.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }

    let namespace = repl
        .namespace()
        .ok_or_else(|| Error::Invariant("RepositoryReplication has no namespace".into()))?;
    let name = repl.name_any();
    let api: Api<RepositoryReplication> = Api::namespaced(ctx.client.clone(), &namespace);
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
    //   `patch_ready_if_changed`, which short-circuits when the `Ready`
    //   condition is unchanged); the waiting, healthy-idle and in-flight paths
    //   pass `phase: None` or do not patch, and the terminal `Succeeded`/`Failed`
    //   stamp comes from the mover at the END of a run. So the value PERSISTS —
    //   potentially a whole schedule interval, until the next run stamps over it.
    //
    // Which is exactly why the warn is unconditional and repeats on every pass
    // (every 30s while a Job is in flight, otherwise up to the requeue cap): the
    // log is the only place this skew surfaces, so it has to keep surfacing
    // until the operator upgrade finishes.
    if let Some(label) = unreadable_phase(repl) {
        io::warn_unreadable_phase("RepositoryReplication", &namespace, &name, label);
    }

    // Count any terminal run this reconciler has not counted yet, and learn the
    // single-flight answer from the same LIST. FIRST, before every gate: a run
    // that finished just before the CR was suspended (or before its repository
    // went un-Ready) must still be counted, and the early returns below would
    // otherwise skip it until its Job TTL-reaped uncounted.
    let observed = observe_and_count_runs(ctx, &job_api, KIND, &name).await?;

    // §14(e): a suspended replication is skipped (surface phase + Ready=Reconciling).
    if repl.spec.suspend {
        observe_held_manual_run(&api, &job_api, repl, &namespace, &name).await?;
        return suspended(&api, repl, &namespace, &name).await;
    }
    heal_resumed_phase(&api, repl, &name, observed.has_active).await?;

    let source_ref = &repl.spec.source_ref;
    // Tenancy (#677) first: admission defers the allowedNamespaces gate when the
    // ClusterRepository did not exist yet. Then the launch-side (mirror Job
    // inputs) store-backed point read (#382 M2). A source that is missing or
    // refused is reported on `Ready` (reason `MissingDependency`/`BlockedOnGrant`)
    // before the error propagates to the error policy's Event + requeue; the
    // ClusterRepository/Repository watch re-enqueues this CR the moment the
    // source appears, so recovery is automatic.
    let repo = resolve_source(ctx, repl, &api, &name, &namespace).await?;

    // Gate on the source repository being strictly Ready. This DELIBERATELY
    // diverges from maintenance's G7 since #413: the #345 circuit breaker
    // pauses replication (fanning `sync-to` Jobs at a degraded backend is
    // doomed work), whereas maintenance is exempt because it is the cure for
    // a Degraded-because-slow repository.
    // #689: a SUSPENDED source repository holds the run under its own
    // `RepositorySuspended` reason.
    let availability = io::repository_availability_cached(ctx, source_ref, &namespace).await?;
    if let Some((reason, message)) = replication_repository_hold(
        availability,
        (
            crate::consts::WAITING_FOR_REPOSITORY_REASON,
            "source repository is not Ready; deferring replication",
        ),
        source_ref,
        &namespace,
    ) {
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

    let driver = RrDriver { repo: &repo };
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

/// Resolve the replication's source repository for this run: the controller-side
/// tenancy gate ([`io::ensure_consumer_tenancy`], #677) and then the store-backed
/// point read. On a missing or refused source, surface it on `Ready` before
/// returning the error (see the call site).
async fn resolve_source(
    ctx: &Context,
    repl: &RepositoryReplication,
    api: &Api<RepositoryReplication>,
    name: &str,
    namespace: &str,
) -> Result<ResolvedRepository> {
    let source_ref = &repl.spec.source_ref;
    let resolved = match io::ensure_consumer_tenancy(ctx, source_ref, namespace).await {
        Ok(()) => io::resolve_repository_ref_cached(ctx, source_ref, namespace).await,
        Err(e) => Err(e),
    };
    let err = match resolved {
        Ok(repo) => return Ok(repo),
        Err(e) => e,
    };
    if let Some((reason, message)) = io::unresolved_repository_report(&err, "source repository") {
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
        .await?;
    }
    Err(err)
}

/// Build + apply the per-slot replication mover Job.
#[allow(clippy::too_many_arguments)]
async fn spawn_replication_job(
    ctx: &Context,
    namespace: &str,
    cr_name: &str,
    job_name: &str,
    repl: &RepositoryReplication,
    repo: &ResolvedRepository,
    slot: DateTime<Utc>,
    trigger: ReplicationRunTrigger,
) -> Result<()> {
    // The DESTINATION is an inline `Backend` on this CR (no Repository object
    // behind it), so its `tls.caBundleRef` resolves relative to the
    // RepositoryReplication's own namespace — the source's bundle was already
    // resolved by `resolve_repository_ref` and rides `repo.ca_bundle_pem`.
    let dest_ca_bundle_pem = io::resolve_backend_ca(
        &ctx.client,
        &repl.spec.destination,
        Some(namespace),
        ctx.operator_namespace.as_deref(),
    )
    .await?;
    let work_spec =
        build_replication_work_spec(repl, repo, namespace, cr_name, dest_ca_bundle_pem)?;

    let mut labels = BTreeMap::new();
    labels.insert(
        COMPONENT_LABEL.to_string(),
        REPLICATION_COMPONENT.to_string(),
    );
    labels.insert(REPLICATION_INSTANCE_LABEL.to_string(), cr_name.to_string());
    // Pool membership, on the SOURCE repository: a `sync-to` mirror reads the
    // source repository, so it counts toward the SOURCE's
    // `spec.concurrency.maxConcurrentJobs`. (The destination is an inline
    // `Backend` on this CR — there is no repository object to have a pool.)
    // Keyed off the RESOLVED source identity, so a `sourceRef` written without
    // a namespace lands in the same pool as every other run against it.
    labels.extend(crate::pool::repo_pool_label(
        crate::pool::MoverJobKind::RepositoryReplication,
        &repo.repository_ref(),
    ));
    // The slot the run covers, plus WHAT asked for it — the Job outlives the
    // reconcile that made it, and the trigger has to survive with it for the
    // outcome metric to attribute cron vs manual.
    let annotations = run_job_annotations(REPLICATION_SLOT_ANNOTATION, slot, trigger);

    // Source filesystem repos need the repo volume mounted; object stores reach the
    // backend over the network.
    let repo_volume =
        io::filesystem_repo_mount_source(&repo.backend).map(|source| VolumeMountSpec {
            source,
            mount_path: io::filesystem_repo_path(&repo.backend).unwrap_or_default(),
            read_only: false,
        });
    // A filesystem DESTINATION needs its volume mounted too — `kopia repository
    // sync-to` writes the mirror into it. Carried in the `source_volume` slot (the Job
    // builder just turns it into a pod volume/mount at the destination's path, which
    // the webhook guarantees differs from the source repo's path, so the two mounts
    // never collide). Object-store destinations reach the backend over the network.
    let dest_volume =
        io::filesystem_repo_mount_source(&repl.spec.destination).map(|source| VolumeMountSpec {
            source,
            mount_path: io::filesystem_repo_path(&repl.spec.destination).unwrap_or_default(),
            read_only: false,
        });
    let owner = io::owner_ref_for(repl, "RepositoryReplication")?;

    // Defensive re-checks of the admission rules (one validator, two callers):
    // (a) a same-kind static/workload-identity auth mix would leak the static side's
    // env into the workload-identity side's ambient credential chain; (b) the
    // destination's static credential Secret must co-reside with the Job (envFrom is
    // namespace-local and replication does not project credentials).
    // (c) no self-mirror: admission skips this when the source did not exist yet
    // at apply time (#677), so it is re-checked here against the live source.
    if !kopiur_api::validate::replication_destination_differs(&repo.backend, &repl.spec.destination)
    {
        return Err(Error::Validation(
            kopiur_api::ValidationError::ReplicationDestinationSameAsSource {
                backend: repl.spec.destination.kind_str().to_string(),
            }
            .to_string(),
        ));
    }
    if let Err(e) = kopiur_api::validate::validate_replication_auth(
        &repo.backend,
        &repl.spec.destination,
        kopiur_api::validate::AuthPairKind::Replication,
    ) {
        return Err(Error::Validation(e.to_string()));
    }
    if let Some(path) = kopiur_api::validate::replication_filesystem_mount_collision(
        &repo.backend,
        &repl.spec.destination,
    ) {
        return Err(Error::Validation(
            kopiur_api::ValidationError::ReplicationMountPathCollision { path }.to_string(),
        ));
    }
    if let Err(e) = kopiur_api::validate::validate_replication_destination_secret_namespace(
        &repl.spec.destination,
        namespace,
    ) {
        return Err(Error::Validation(e.to_string()));
    }
    // One replicate pod touches BOTH backends: a workload identity on either
    // names the SA the pod runs as (admission guarantees a both-WI pair agrees),
    // and an Azure-WI on either side requires the pod label.
    let mover_identity = io::ensure_mover_identity(
        &ctx.client,
        namespace,
        &[&repo.backend, &repl.spec.destination],
        ctx.mover_service_account.as_deref(),
        ctx.mover_role_kind.as_str(),
        &ctx.mover_clusterrole,
    )
    .await?;
    mover_identity.decorate_labels(&mut labels);

    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        namespace,
        &io::CredsPrefix::replication(cr_name),
        &owner,
        repo,
        // RepositoryReplication has no credentialProjection of its own; the source
        // repo's Secret must co-reside (the CR lives in the source's namespace).
        false,
        io::repo_kind_str(repl.spec.source_ref.kind),
        &repl.spec.source_ref.name,
    )
    .await?;
    if creds.projected > 0 {
        ctx.metrics
            .inc_secrets_projected(namespace, creds.projected);
    }
    // The DESTINATION backend's own credentials (issue #200): one replicate pod
    // touches TWO backends. Verify the destination Secret is present before launching
    // a Job that would otherwise hang on a missing-Secret `envFrom` (a workload-
    // identity or filesystem destination carries no such Secret and is skipped).
    let dest_secret = io::backend_auth_secret_ref(&repl.spec.destination);
    if let Some(secret) = dest_secret {
        let dest_names = [secret.name.clone()];
        let creds_ctx = io::CredsContext {
            secret_names: &dest_names,
            repo_kind: "RepositoryReplication destination",
            repo_name: cr_name,
            repo_secret_namespace: secret.namespace.as_deref(),
        };
        io::ensure_creds_present(&ctx.client, namespace, &creds_ctx).await?;
    }
    // Source Secrets load verbatim (kopia reads the plain names at connect and
    // persists them); the destination Secret rides under `KOPIUR_DEST_`.
    let creds_secrets = replication_creds_env_from(creds.names, &repo.encryption, dest_secret);

    let resolved_mover = kopiur_api::common::resolve_mover(
        repo.mover_defaults.as_ref(),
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
            .or(Some(REPLICATION_JOB_TTL_SECS)),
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
        extra_env: Vec::new(),
        annotations,
        // #707 review: the resolved per-run cache volume (see `replication_cache`).
        cache_volume: crate::cache::replication_cache(
            resolved_mover.cache.as_ref(),
            std::num::NonZeroU32::MIN,
        )?
        .0,
        scratch_volume: None,
        readiness_exec: None,
    };
    let job = jobs::build_job(&inputs)?;
    io::apply_mover_objects(&ctx.client, namespace, job_name, None, &job).await?;
    Ok(())
}

/// Build the replication mover work spec. Pure (no IO) so the source→destination
/// mapping is unit-testable: connect to the source repository, sync-to the
/// destination backend.
pub fn build_replication_work_spec(
    repl: &RepositoryReplication,
    repo: &ResolvedRepository,
    namespace: &str,
    cr_name: &str,
    dest_ca_bundle_pem: Option<String>,
) -> Result<MoverWorkSpec> {
    let sync = repl.spec.sync.unwrap_or_default();
    // #707 review: honor `mover.cache` (over the source repository's
    // `moverDefaults.cache`). One kopia cache: the source is connected, the
    // destination is written through its blob storage by `sync-to`.
    let (_, cache) = crate::cache::replication_cache(
        crate::cache::effective_cache(
            repo,
            repl.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
        )
        .as_ref(),
        std::num::NonZeroU32::MIN,
    )?;
    Ok(MoverWorkSpec {
        version: 1,
        operation: Operation::Replicate(ReplicateOp {
            destination: backend_to_repository_connect(&repl.spec.destination, dest_ca_bundle_pem),
            // Additive sync by default (never prune the destination automatically).
            delete_extra: sync.delete_extra,
            parallel: sync.parallel,
            must_exist: sync.must_exist,
            times: sync.times,
            update: sync.update,
            max_download_speed_bytes_per_second: sync.max_download_speed_bytes_per_second,
            max_upload_speed_bytes_per_second: sync.max_upload_speed_bytes_per_second,
        }),
        // Replication does not snapshot; a stable sentinel identity (like maintenance).
        identity: ResolvedIdentity {
            username: "kopiur-replication".to_string(),
            hostname: namespace.to_string(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(&repo.backend, repo.ca_bundle_pem.clone()),
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "RepositoryReplication".to_string(),
            name: cr_name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache,
        throttle: io::throttle_spec(repo.mover_defaults.as_ref()),
    })
}

/// Assemble the replication mover's `envFrom` credential set (issue #200): the
/// SOURCE repository's Secrets verbatim, plus the DESTINATION backend's Secret under
/// the [`DEST_ENV_PREFIX`](kopiur_api::creds::DEST_ENV_PREFIX) so its keys can't
/// collide with the source's identically named ones (the mover remaps them for the
/// `sync-to` subprocess only). The destination is appended WITHOUT deduping against
/// the source: a Secret referenced by both sides is loaded twice — once plain for the
/// source, once prefixed for the destination — because kopia reads the two copies
/// under different env-var names. A workload-identity or filesystem destination has
/// no auth Secret (`None`) and contributes nothing.
fn replication_creds_env_from(
    source_names: Vec<String>,
    source_encryption: &kopiur_api::common::Encryption,
    dest_secret: Option<&kopiur_api::common::SecretRef>,
) -> Vec<jobs::CredsEnvFrom> {
    let mut creds = io::repo_creds(source_names, source_encryption);
    if let Some(secret) = dest_secret {
        creds.push(jobs::CredsEnvFrom::prefixed(
            secret.name.clone(),
            kopiur_api::creds::DEST_ENV_PREFIX,
        ));
    }
    creds
}

/// Deterministic, ≤52-char, DNS-1123-safe per-slot replication Job name:
/// `<cr>-repl-<unix_slot>` (truncate+hash long names, like maintenance).
fn replication_job_name(cr: &str, slot: DateTime<Utc>) -> String {
    suffixed_job_name(cr, &format!("-repl-{}", slot.timestamp()))
}

impl ReplicationCr for RepositoryReplication {
    type Phase = RepositoryReplicationPhase;
    const KIND: ReplicationKind = KIND;
    const KIND_STR: &'static str = "RepositoryReplication";
    const SUSPENDED: Self::Phase = RepositoryReplicationPhase::Suspended;
    const FAILED: Self::Phase = RepositoryReplicationPhase::Failed;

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
            Some(RepositoryReplicationPhase::Suspended) => true,
            Some(
                RepositoryReplicationPhase::Pending
                | RepositoryReplicationPhase::Replicating
                | RepositoryReplicationPhase::Succeeded
                | RepositoryReplicationPhase::Failed
                | RepositoryReplicationPhase::Unknown(_),
            )
            | None => false,
        }
    }
    /// Delegated to [`RepositoryReplicationPhase::is_unknown`], whose exhaustive
    /// `match` lives in `kopiur_api` (not an `if let … Unknown(_)` probe the
    /// phase ratchet is blind to).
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
    /// Mirror the destination backend kind for the print column (deterministic).
    fn extend_ready_status(&self, status: &mut serde_json::Value) {
        status["destinationBackend"] = serde_json::json!(self.spec.destination.kind_str());
    }
}

/// The `RepositoryReplication` hooks of the shared scheduling pass.
struct RrDriver<'a> {
    /// The source repository (the only repository object; the destination is
    /// an inline `Backend`).
    repo: &'a ResolvedRepository,
}

impl ReplicationDriver for RrDriver<'_> {
    type Cr = RepositoryReplication;
    const NOUN: &'static str = "replication";

    fn source(&self) -> &ResolvedRepository {
        self.repo
    }
    fn cron_job_name(name: &str, slot: DateTime<Utc>) -> String {
        replication_job_name(name, slot)
    }
    fn extra_condition(&self) -> Option<ExtraCondition> {
        None
    }
    async fn spawn(
        &self,
        pass: &Pass<'_, Self>,
        job_name: &str,
        slot: DateTime<Utc>,
        trigger: ReplicationRunTrigger,
    ) -> Result<()> {
        let (ctx, namespace, name, repl) = (pass.ctx, pass.namespace, pass.name, pass.repl);
        spawn_replication_job(
            ctx, namespace, name, job_name, repl, self.repo, slot, trigger,
        )
        .await
    }
    /// Nudge the SOURCE repository to re-verify its backend, unconditionally: the
    /// replication mover writes no `status.failure` block (condition-message-only),
    /// so there is no op/class to gate on.
    async fn after_job_failed(&self, pass: &Pass<'_, Self>) {
        let source = &pass.repl.spec.source_ref;
        io::nudge_repository_reverify(pass.ctx, source, pass.namespace, pass.name).await;
    }
    async fn on_idle(&self, _pass: &Pass<'_, Self>) -> Result<()> {
        Ok(())
    }
}

/// `error_policy` for the `RepositoryReplication` controller.
pub fn error_policy(
    obj: std::sync::Arc<RepositoryReplication>,
    err: &Error,
    ctx: std::sync::Arc<Context>,
) -> Action {
    error_policy_for("RepositoryReplication", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
mod tests;
