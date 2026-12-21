//! Verify mover-Job naming and spawn: the per-slot deterministic Job name, the
//! Job site, the central-privilege gate, and the Job assembly itself.

use crate::consts::{
    COMPONENT_LABEL, VERIFY_COMPONENT, VERIFY_INSTANCE_LABEL, VERIFY_MEMBER_LABEL,
    VERIFY_POOL_LABEL, VERIFY_REPO_LABEL, VERIFY_SLOT_ANNOTATION,
};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self, JobLimits, MoverJobInputs};
use crate::naming::{repo_label, short_hash, suffixed_job_name};
use chrono::{DateTime, Utc};
use kopiur_api::{SnapshotPolicy, Verification};
use kube::ResourceExt;
use std::collections::BTreeMap;

use super::{VerifyTarget, VerifyTierKind, build_verify_work_spec, scratch_volume, stamp_key};

/// How long a finished verify Job lingers before TTL-reaping.
const VERIFY_JOB_TTL_SECS: i64 = 3600;

/// Deterministic, ≤52-char, DNS-1123-safe per-slot verify Job name:
/// `<policy>-vfy-<q|d>-<unix_slot>` (truncate+hash long policy names, like
/// maintenance).
///
/// `repo6` is the 6-hex per-repository tag ([`crate::naming::repo_tag6`]),
/// present ONLY for a multi-repository policy: `<policy>-vfy-<q|d>-<r6>-<unix>`.
/// `member_tag` is the 12-hex per-member tag ([`member_tag`](super::member_tag)), present for every
/// member of a `pvcSelector` policy (#456) — a one-match selector included:
/// `<policy>-vfy-<q|d>[-<r6>]-m<m6>-<unix>`. Both are spliced BETWEEN the tier
/// and the unix slot, so the single-repo non-selector shape (both `None`) stays
/// byte-identical to every prior operator and an in-flight slot's Job is still
/// found by name across an upgrade (slot continuity — a renamed slot would
/// double-spawn).
///
/// The cap is **52, not 63**: the remaining 11 bytes of the 63-byte label budget
/// are reserved for the `-<5-char>` pod-name suffix Kubernetes appends.
///
/// Worst case (both tags present) the suffix is 38 bytes —
/// `-vfy-` + tier + `-<6 hex>` + `-m<12 hex>` + `-` + a 10-digit unix slot — so
/// the policy-name budget is 14 and a truncated name keeps 5 chars plus its
/// 8-hex [`short_hash`]. That is still total and still unambiguous: the hash is
/// over the FULL policy name, the suffix is appended WHOLE (so truncation can
/// never merge two members or two tiers), the tail after `-vfy-` is hex and
/// digits only — `vfy` is not hex — so [`job_tier`](super::job_tier)'s `rsplit_once("-vfy-")`
/// always splits on the separator this function wrote, and `keep >= 1` means
/// the name can never begin with `-`.
pub(super) fn verify_job_name(
    policy: &str,
    tier: VerifyTierKind,
    slot: DateTime<Utc>,
    repo6: Option<&str>,
    member_tag: Option<&str>,
) -> String {
    let repo_seg = repo6.map(|r6| format!("-{r6}")).unwrap_or_default();
    let member_seg = member_tag.map(|m6| format!("-m{m6}")).unwrap_or_default();
    let suffix = format!(
        "-vfy-{}{repo_seg}{member_seg}-{}",
        tier.tag(),
        slot.timestamp()
    );
    suffixed_job_name(policy, &suffix)
}

/// **Pure.** The repository identity a verify Job is counted under for
/// `spec.concurrency.maxConcurrentVerifyJobs` (#892): the
/// [`VERIFY_POOL_LABEL`] value, and the key the verify ledger reserves and
/// queues under.
///
/// Built from the RESOLVED repository's normalized ref, never the spec's ref:
/// a `Repository` ref written without a namespace would otherwise hash to a
/// different value and split one repository's cap in two. The same value
/// therefore comes out for every policy, every policy namespace, and both job
/// sites (in-namespace and Central), which is what makes one selector count
/// them all.
pub(super) fn verify_pool_key(repo: &ResolvedRepository) -> String {
    kopiur_api::naming::label_value(&repo_label(&repo.repository_ref()))
}

/// **Pure.** The verify queue's identity for one (policy, repository, member)
/// cell: the parts of [`verify_job_name`] that do NOT change while the cell
/// waits — the Job namespace, the policy segment ([`verify_name_key`]), the
/// multi-repo tag and the member tag — and none of those that do (the tier
/// and the unix slot).
///
/// The queue must rank by this, not by the per-slot Job key: a cell that has
/// never verified is due for a NEW slot every cron period, and a cell can move
/// from quick to deep while it waits (#892 fix round).
pub(super) fn verify_cell_key(
    job_namespace: &str,
    name_key: &str,
    repo6: Option<&str>,
    member_tag: Option<&str>,
) -> String {
    format!(
        "{job_namespace}/{name_key}|{}|{}",
        repo6.unwrap_or("-"),
        member_tag.unwrap_or("-")
    )
}

/// **Pure.** The labels a verify Job carries before the mover identity adds
/// its own: component, policy, the #456 member tag, the multi-repo tag, and
/// the #892 verify-pool membership.
///
/// The instance value is [`kopiur_api::naming::label_value`] of the policy
/// name (#887) — what [`super::flight::verify_flight_selector`] selects on.
pub(super) fn verify_job_labels(
    policy_name: &str,
    target: &VerifyTarget<'_>,
) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    labels.insert(COMPONENT_LABEL.to_string(), VERIFY_COMPONENT.to_string());
    labels.insert(
        VERIFY_INSTANCE_LABEL.to_string(),
        kopiur_api::naming::label_value(policy_name),
    );
    // #456 fan-out: label the member so the per-member single-flight can tell
    // sibling members apart client-side. Present for every `pvcSelector`
    // member (a one-match selector included); absent only for a non-selector
    // source, whose label set therefore stays byte-identical.
    if let Some(m6) = target.member_tag {
        labels.insert(VERIFY_MEMBER_LABEL.to_string(), m6.to_string());
    }
    // Multi-repo: scope the single-flight selector per (policy, repository) so
    // the N per-repo verifies run concurrently while each repository still gets
    // at most one Job. Single-repo Jobs deliberately stay unlabeled, matching
    // in-flight Jobs from older operators.
    if let Some(r6) = target.repo_key.as_deref().map(crate::naming::repo_tag6) {
        labels.insert(VERIFY_REPO_LABEL.to_string(), r6);
    }
    // #892: every verify Job, capped or not, so turning the cap on later (or
    // the next operator) counts Jobs already in flight.
    labels.insert(VERIFY_POOL_LABEL.to_string(), verify_pool_key(target.repo));
    labels
}

/// A verify Job that passed its pre-flight and is ready to apply.
#[derive(Debug)]
pub(super) struct PreparedVerifyJob {
    /// The built mover Job.
    job: k8s_openapi::api::batch::v1::Job,
    /// Credential Secrets projected while preparing it, for the
    /// `kopiur_secrets_projected` metric — counted only once the Job exists,
    /// so a cell that prepares on every poll while it queues is not counted
    /// per poll.
    projected: u64,
}

/// The fallible pre-flight of one per-slot verification mover Job: the work
/// spec, the mover identity, the repository credentials, the central
/// privilege gate and the Job build — everything EXCEPT the apply.
///
/// Split from [`apply_verify_job`] so the caller can run it BEFORE taking a
/// verify slot (#892): a cell whose pre-flight keeps failing (its credential
/// Secret is missing, its privileged opt-in is absent) then never holds a slot
/// or a queue place, and cannot stall the repository's other cells.
#[allow(clippy::too_many_arguments)]
pub(super) async fn prepare_verify_job(
    config: &SnapshotPolicy,
    ctx: &Context,
    target: &VerifyTarget<'_>,
    place: (&str, &io::RepoJobSite),
    policy_name: &str,
    job_name: &str,
    verification: &Verification,
    tier: VerifyTierKind,
    slot: DateTime<Utc>,
) -> Result<PreparedVerifyJob> {
    // `namespace` is the policy's: the identity and the status the mover
    // patches live there. `job_ns` is where the Job, its ServiceAccount and the
    // repository credentials are.
    let (namespace, site) = place;
    let job_ns = site.namespace(namespace);
    let repo = target.repo;
    let work_spec = build_verify_work_spec(
        config,
        repo,
        namespace,
        policy_name,
        verification,
        tier,
        target.repo_key.clone(),
        target.source_path,
        stamp_key(target.repo_key.as_deref(), target.member_tag),
    )?;

    let mut labels = verify_job_labels(policy_name, target);
    let mut annotations = BTreeMap::new();
    annotations.insert(VERIFY_SLOT_ANNOTATION.to_string(), slot.to_rfc3339());

    // Filesystem repos need the repo volume mounted; object stores reach the backend
    // over the network. Mounted read-write (verify reads, deep restore writes scratch).
    let repo_volume = io::filesystem_repo_volume(
        &repo.backend,
        kopiur_mover::workspec::RepositoryAccess::ReadWrite,
    );
    let owner = io::owner_ref_for(config, "SnapshotPolicy")?;

    let mover_identity = crate::snapshot::repo_job_identity(ctx, site, namespace, repo).await?;
    mover_identity.decorate_labels(&mut labels);

    // Per-repo creds prefix for multi (`<policy>-vfy-<r6>`): N concurrent
    // per-repo verifies must never share a projected-Secret name for different
    // repositories. Single-repo keeps the classic `<policy>-vfy` prefix so
    // projected Secret names stay byte-identical.
    let creds_prefix = match target.repo_key.as_deref().map(crate::naming::repo_tag6) {
        Some(r6) => io::CredsPrefix::verification_for_repo(policy_name, &r6),
        None => io::CredsPrefix::verification(policy_name),
    };
    // A central mover reads the Secret(s) in the operator namespace, where a
    // ClusterRepository keeps them. Projection is off there: a projected copy
    // must be owned by a CR in the Job's namespace.
    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        job_ns,
        &creds_prefix,
        &owner,
        repo,
        match site {
            io::RepoJobSite::InNamespace => config
                .spec
                .credential_projection
                .as_ref()
                .is_some_and(|p| p.enabled),
            io::RepoJobSite::Central { .. } => false,
        },
        target.rref.kind.kind_str(),
        &target.rref.name,
    )
    .await?;
    let projected = creds.projected;
    let creds_secrets = io::repo_creds(creds.names, &repo.encryption);

    // The verify mover inherits the repository's moverDefaults (security context,
    // placement, resources, TTL, cache) merged under the recipe's mover (ADR-0004
    // §1/§2). The cache *volume* is resolved separately below (verify never attaches
    // the backup's persistent cache PVC); the cache *budgets* ride the work-spec.
    let resolved_mover = kopiur_api::common::resolve_mover_spec(
        repo.mover_defaults.as_ref(),
        config.spec.mover.as_ref(),
    );
    let limits = JobLimits {
        ttl_seconds_after_finished: resolved_mover
            .ttl_seconds_after_finished
            .or(Some(VERIFY_JOB_TTL_SECS)),
        ..JobLimits::default()
    };
    central_privilege_gate(ctx, config, &resolved_mover, namespace, site).await?;

    let inputs = MoverJobInputs {
        name: job_name,
        namespace: job_ns,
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
        // Inherit moverDefaults.cache (overlaid by the recipe's mover.cache) for the
        // kopia cache volume — but always per-run ephemeral, never the backup's warm
        // persistent PVC (see `verify_cache_volume`). Same `effective_cache` source as
        // the cache budgets in `build_verify_work_spec`.
        cache_volume: crate::cache::verify_cache_volume(
            crate::cache::effective_cache(
                repo,
                config.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
            )
            .as_ref(),
        ),
        // Deep verify restores into DEEP_SCRATCH_PATH; mount a writable volume there
        // (sized PVC if `capacity` is set, else emptyDir). Quick verify needs none.
        scratch_volume: match tier {
            VerifyTierKind::Deep => verification
                .deep
                .as_ref()
                .map(|deep| scratch_volume(crate::cache::effective_scratch(repo, deep).as_ref())),
            VerifyTierKind::Quick => None,
        },
        readiness_exec: None,
    };
    let mut job = jobs::build_job(&inputs)?;
    match site {
        io::RepoJobSite::InNamespace => {}
        // No owner reference can cross namespaces: the policy's UID label
        // stands in for it, and the policy's finalizer deletes the Job.
        io::RepoJobSite::Central { .. } => io::mark_central_policy(
            &mut job.metadata,
            namespace,
            policy_name,
            &config.uid().unwrap_or_default(),
        ),
    }
    Ok(PreparedVerifyJob { job, projected })
}

/// Apply a [`PreparedVerifyJob`]: the one step of the launch that runs under
/// the verify-slot reservation.
pub(super) async fn apply_verify_job(
    ctx: &Context,
    job_ns: &str,
    job_name: &str,
    prepared: &PreparedVerifyJob,
) -> Result<()> {
    io::apply_mover_objects(&ctx.client, job_ns, job_name, None, &prepared.job).await?;
    if prepared.projected > 0 {
        ctx.metrics
            .inc_secrets_projected(job_ns, prepared.projected);
    }
    Ok(())
}

/// Where this repository's verification Jobs run. A `Central` repository on an
/// install that cannot run movers centrally parks the policy with the reason:
/// verification never falls back to the workload namespace, which is where a
/// `Central` repository promises to keep its credentials out of.
pub(super) fn verify_site(ctx: &Context, repo: &ResolvedRepository) -> Result<io::RepoJobSite> {
    io::RepoJobSite::of(
        repo.kind,
        repo.execution,
        ctx.operator_namespace.as_deref(),
        matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
    )
    .map_err(|(_, message)| {
        Error::Validation(format!(
            "verification cannot run: {message}. Verification retries on the next reconcile"
        ))
    })
}

/// **Pure.** The policy segment of a verify Job's name. A central Job shares
/// the operator namespace with the Jobs of every other namespace, so its
/// segment also carries a hash of the policy's namespace and name: two
/// same-named policies then never share a slot's Job.
pub(super) fn verify_name_key(site: &io::RepoJobSite, namespace: &str, policy: &str) -> String {
    match site {
        io::RepoJobSite::InNamespace => policy.to_string(),
        io::RepoJobSite::Central { .. } => {
            format!("{policy}-{}", short_hash(&format!("{namespace}/{policy}")))
        }
    }
}

/// The message for a verify Job name that another owner already holds.
pub(super) fn verify_job_conflict_message(namespace: &str, job: &str) -> String {
    format!(
        "Job `{namespace}/{job}` already exists and belongs to a different SnapshotPolicy, so \
         this verification will not use it. It is usually the remains of a deleted policy of \
         the same name, and it expires by its TTL. Fix: wait for it to be deleted, or delete it"
    )
}

/// A central verify pod runs in the operator namespace with the security
/// context the policy authored. An elevated one needs the opt-in of both
/// namespaces, exactly as a central backup does: the workload namespace cannot
/// consent to a privileged pod in the operator namespace.
async fn central_privilege_gate(
    ctx: &Context,
    config: &SnapshotPolicy,
    resolved_mover: &kopiur_api::common::ResolvedMover,
    namespace: &str,
    site: &io::RepoJobSite,
) -> Result<()> {
    let io::RepoJobSite::Central { namespace: central } = site else {
        return Ok(());
    };
    // #832: a recipe's tolerations cannot widen where an operator-namespace pod runs.
    io::refuse_central_recipe_tolerations(
        config.spec.mover.as_ref(),
        &format!("SnapshotPolicy `{namespace}/{}`", config.name_any()),
        Some(central),
    )?;
    let privileged_mode = config.spec.mover.as_ref().and_then(|m| m.privileged_mode);
    if !kopiur_api::common::requires_privilege_resolved(
        Some(&resolved_mover.security_context),
        resolved_mover.pod_security_context.as_ref(),
        privileged_mode,
    ) {
        return Ok(());
    }
    match io::privileged_opt_in_missing(&ctx.client, namespace, central).await? {
        None => Ok(()),
        Some(gate_ns) => Err(Error::BlockedOnGrant(format!(
            "verification of SnapshotPolicy `{namespace}/{}` asks for an elevated mover, and \
             namespace `{gate_ns}` has not opted in to privileged movers. Under \
             `execution.mode: Central` the verify pod runs in the operator namespace, so that \
             namespace must opt in as well as the policy's. Fix: remove the elevated \
             `securityContext` or `privilegedMode` from the mover, or annotate namespace \
             `{gate_ns}` with `{}: \"true\"`",
            config.name_any(),
            kopiur_api::consts::PRIVILEGED_MOVERS_ANNOTATION,
        ))),
    }
}
