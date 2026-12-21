//! One verification step for one (repository x member) cell: decide, gate on the
//! single-flight slot, spawn, and track to terminal.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::snapshot::job_terminal_state;
use crate::snapshot_schedule::{
    SLOT_REQUEUE_CAP as REQUEUE_CAP, SLOT_REQUEUE_RUNNING as REQUEUE_RUNNING,
};
use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::{SnapshotPolicy, Verification};
use kube::{Api, ResourceExt};
use std::time::Duration;

use super::{
    VerifyTierKind, apply_under_slot, due_tier, has_active_verify_job, idle_requeue,
    next_verify_wakeup, prepare_verify_job, verification_unlocked, verify_job_conflict_message,
    verify_job_name, verify_name_key, verify_pool_key, verify_site,
};

/// Requeue after a failed verify Job (re-check / bounded retry once TTL-reaped).
const REQUEUE_FAILED: Duration = Duration::from_secs(300);

/// One repository's verify-scheduling inputs, prepared by the `SnapshotPolicy`
/// reconciler per target. The single-repo shape passes exactly one with
/// `repo_key: None` (byte-identical behavior — flat `status.lastVerified`
/// anchor, un-suffixed Job names, mover stamps the flat field); a multi-repo
/// policy passes one per READY repository with `repo_key: Some(_)`.
pub struct VerifyTarget<'a> {
    /// The spec's ref for this repository, as written (creds naming + resolution).
    pub rref: &'a kopiur_api::common::RepositoryRef,
    /// The resolved repository surface.
    pub repo: &'a ResolvedRepository,
    /// `Some(normalized repo key)` for a multi-repo policy — flows into the
    /// Job name's `<r6>` segment, the [`VERIFY_REPO_LABEL`](crate::consts::VERIFY_REPO_LABEL) single-flight
    /// scope, and the work spec (so the mover stamps the entry-keyed
    /// `verificationStamps[<key>]` instead of the flat field). `None` =
    /// single-repo.
    pub repo_key: Option<String>,
    /// This target's last-verified anchor: the flat `status.lastVerified` for
    /// single-repo; the folded per-repo entry for multi (each repository
    /// catches up on its own schedule, so a fresh repo B is immediately due
    /// without repo A's recent verify deferring it).
    pub last_verified: Option<DateTime<Utc>>,
    /// Whether THIS repository holds a verifiable snapshot from this policy
    /// (#168 gate input).
    pub has_successful: bool,
    /// The DERIVED kopia source path this cell verifies (#456), passed to the
    /// identity kernel verbatim. `None` reproduces the pre-#456 identity: the
    /// governing source's own `pvc`/`nfs`/`sourcePathOverride`, and a PATHLESS
    /// identity for a zero-source legacy policy.
    pub source_path: Option<&'a str>,
    /// `Some(12-hex member tag)` for every member of a `pvcSelector` policy
    /// (#456) — including a selector currently matching exactly ONE PVC, which
    /// is deliberately not collapsed; `None` only for a non-selector source.
    /// See [`VerifyMember::member_tag`](super::VerifyMember::member_tag).
    ///
    /// Orthogonal to [`Self::repo_key`]: the repo dimension
    /// drives `repo_tag6`, the [`VERIFY_REPO_LABEL`](crate::consts::VERIFY_REPO_LABEL) value and the projected
    /// credentials prefix (members under one (policy, repository) SHARE that
    /// Secret), while this drives only the `-m<6>` Job-name segment, the
    /// [`VERIFY_MEMBER_LABEL`](crate::consts::VERIFY_MEMBER_LABEL) value and the stamp key's member segment.
    pub member_tag: Option<&'a str>,
}

/// What happened to one (repository x member) verify cell this pass.
///
/// Exhaustive so the policy reconciler's roll-up (today: "is anything queued
/// behind the verify cap?") must place every outcome; a new one cannot
/// compile until it is classified there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyCellOutcome {
    /// `spec.verification` is absent.
    Unconfigured,
    /// No tier is due yet, or the #168 gate is still locked.
    NotDue,
    /// A due tier is held by this policy's own sequencing: another member's
    /// deep Job is running, or a Job already holds this cell's single-flight
    /// slot.
    Held,
    /// This slot's Job is running.
    Running,
    /// This slot's Job has finished, successfully or not.
    Finished,
    /// This pass created the slot's Job.
    Spawned,
    /// A due verify is waiting for a slot under the repository's
    /// `spec.concurrency.maxConcurrentVerifyJobs` (#892).
    Queued {
        /// Effective live verify Jobs on the repository when it was refused.
        live: usize,
        /// The cap it was refused against.
        cap: std::num::NonZeroUsize,
    },
}

/// What one (repository x member) verify cell asked of the reconciler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyStepResult {
    /// The requeue this cell wants, or `None` when `spec.verification` is
    /// absent (no behavior change — the caller keeps its steady cadence).
    pub requeue: Option<Duration>,
    /// A **deep**-tier Job for this cell is in flight (just spawned, or still
    /// running). The caller must not start another member's deep Job in the
    /// same reconcile: deep members run SEQUENTIALLY because each provisions
    /// its own `deep.capacity` of scratch, so a 4-PVC policy at `500Gi` would
    /// otherwise ask the cluster for 2 TiB of ephemeral storage at once.
    /// Correctness is never at stake (the scratch volume is per-Job — an
    /// `Ephemeral` PVC or an `emptyDir`, never a shared one); this is a cost
    /// guard.
    ///
    /// A deep cell QUEUED behind the verify cap also sets this: the deep hold
    /// must keep holding while the drill waits, or a sibling member's deep
    /// verify could start ahead of it in the same pass.
    pub deep_active: bool,
    /// What happened to the cell.
    pub outcome: VerifyCellOutcome,
}

impl VerifyStepResult {
    /// The "verification is not configured" answer.
    fn unconfigured() -> Self {
        Self {
            requeue: None,
            deep_active: false,
            outcome: VerifyCellOutcome::Unconfigured,
        }
    }
    /// A requeue with no deep Job in flight.
    fn requeue(d: Duration, outcome: VerifyCellOutcome) -> Self {
        Self {
            requeue: Some(d),
            deep_active: false,
            outcome,
        }
    }
}

/// **Pure.** The answer for a due cell refused by the verify cap: re-poll on
/// the jittered pool cadence ([`crate::pool::pool_wait_requeue`], 30–60s per
/// policy) rather than a flat 30s, so a queue of policies that all became due
/// together does not re-synchronize into one herd every cycle.
pub(super) fn queued_result(
    policy_namespace: &str,
    policy_name: &str,
    tier: VerifyTierKind,
    live: usize,
    cap: std::num::NonZeroUsize,
) -> VerifyStepResult {
    VerifyStepResult {
        requeue: Some(crate::pool::pool_wait_requeue(
            "SnapshotPolicy",
            Some(policy_namespace),
            policy_name,
        )),
        deep_active: tier == VerifyTierKind::Deep,
        outcome: VerifyCellOutcome::Queued { live, cap },
    }
}

/// The body of [`verify_step_at`](super::verify_step_at): decide, gate on the
/// single-flight slot and the verify cap, spawn, and track to terminal.
/// `flags` is `(has_discovered, deep_hold)`.
pub(super) async fn verify_cell(
    config: &SnapshotPolicy,
    ctx: &Context,
    target: &VerifyTarget<'_>,
    namespace: &str,
    flags: (bool, bool),
    now: DateTime<Utc>,
) -> Result<VerifyStepResult> {
    let (has_discovered, deep_hold) = flags;
    let Some(verification) = config.spec.verification.as_ref() else {
        return Ok(VerifyStepResult::unconfigured());
    };
    let repo = target.repo;
    let has_successful = target.has_successful;
    let name = config.name_any();
    // #456: a fanned-out policy seeds each member's cron spread by
    // `<uid>|<path>`, so N members do not all fire in the same second (N
    // concurrent quick verifies, or a stampede of deep ones). A one-member
    // policy keeps the bare UID seed, so its slots are byte-identical.
    let seed = match target.member_tag {
        None => config.uid().unwrap_or_else(|| name.clone()),
        Some(_) => format!(
            "{}|{}",
            config.uid().unwrap_or_else(|| name.clone()),
            target.source_path.unwrap_or_default()
        ),
    };
    let last_verified = target.last_verified;
    let repo6 = target.repo_key.as_deref().map(crate::naming::repo_tag6);
    // GitHub #174 item 3, both scheduling inputs: a per-cron `timezone` wins, else
    // the repository's `scheduleDefaults.timezone`, else UTC; and a per-cron
    // `jitter` wins, else `scheduleDefaults.jitter`, else no jitter.
    let repo_defaults = repo.schedule_defaults.as_ref();

    // #168 gate: never schedule a verify before a verifiable snapshot exists — the
    // tier_after catch-up would otherwise fire a Job on the first reconcile, before
    // any backup, and the mover fails hard. Unlocked once this policy has a Succeeded
    // snapshot OR its repo already carries discovered (adopted) or replicated
    // snapshots (a replication DEST repo holding only copies is not empty). The
    // probe itself ([`discovered_identities`](super::discovered_identities)) is hoisted to per-target by
    // the caller — it is a per-REPOSITORY fact, so repeating it per member would
    // multiply the LIST by the member count for no new information.
    let unlocked = verification_unlocked(has_successful, has_discovered);

    let Some((tier, slot)) = due_tier(
        verification,
        &seed,
        last_verified,
        now,
        repo_defaults,
        unlocked,
    ) else {
        if !unlocked {
            tracing::debug!(
                policy = %name,
                "verification waiting for the first successful backup"
            );
        }
        return Ok(VerifyStepResult::requeue(
            idle_requeue(
                verification,
                &seed,
                last_verified,
                now,
                repo_defaults,
                unlocked,
            ),
            VerifyCellOutcome::NotDue,
        ));
    };

    // Sequential deep tier: another member's deep Job is already running this
    // reconcile, so hold this one rather than provisioning a second scratch
    // volume of `deep.capacity` alongside it. Re-evaluated on the prompt
    // running cadence, so the held member starts as soon as the first finishes.
    if tier == VerifyTierKind::Deep && deep_hold {
        tracing::debug!(
            policy = %name,
            member = target.member_tag.unwrap_or("<single>"),
            "deep verification waiting: another member's deep Job is running (one at a time)"
        );
        return Ok(VerifyStepResult {
            requeue: Some(REQUEUE_RUNNING),
            deep_active: true,
            outcome: VerifyCellOutcome::Held,
        });
    }

    let site = verify_site(ctx, repo)?;
    let uid = config.uid().unwrap_or_default();
    let job_name = verify_job_name(
        &verify_name_key(&site, namespace, &name),
        tier,
        slot,
        repo6.as_deref(),
        target.member_tag,
    );
    // #892: the verify queue's identity for this cell, the same across its
    // slots and tiers (see [`verify_cell_key`]).
    let cell_key = super::cell_key_for(&site, namespace, &name, target);
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), site.namespace(namespace));
    match job_api.get_opt(&job_name).await? {
        Some(job) if site.is_foreign(&job.metadata, io::is_policys(&job.metadata, &uid)) => {
            Err(Error::MissingDependency(verify_job_conflict_message(
                site.namespace(namespace),
                &job_name,
            )))
        }
        Some(job) => match job_terminal_state(&job) {
            // Success: the mover stamped lastVerified; sleep until the next slot.
            // The terminal Job (its env carries the whole run spec) self-reaps
            // via its TTL — it is the slot-handled marker until then.
            Some(true) => Ok(VerifyStepResult::requeue(
                next_verify_wakeup(verification, &seed, Some(now), now, repo_defaults)
                    .min(REQUEUE_CAP),
                VerifyCellOutcome::Finished,
            )),
            // Failure: the failed Job lingers to its TTL as the bounded-retry
            // backoff (and keeps the pod logs).
            Some(false) => Ok(VerifyStepResult::requeue(
                REQUEUE_FAILED,
                VerifyCellOutcome::Finished,
            )),
            None => Ok(VerifyStepResult {
                requeue: Some(REQUEUE_RUNNING),
                deep_active: tier == VerifyTierKind::Deep,
                outcome: VerifyCellOutcome::Running,
            }),
        },
        None => {
            spawn_if_slot_free(
                config,
                ctx,
                target,
                (namespace, &site),
                &job_api,
                (&name, &job_name, &cell_key),
                verification,
                tier,
                slot,
                repo6.as_deref(),
            )
            .await
        }
    }
}

/// The single-flight check + spawn for a slot that has no Job yet — the
/// `None` arm of [`verify_step`]'s per-slot lookup, extracted so `verify_step`
/// stays under the cognitive-complexity ratchet.
#[allow(clippy::too_many_arguments)]
async fn spawn_if_slot_free(
    config: &SnapshotPolicy,
    ctx: &Context,
    target: &VerifyTarget<'_>,
    place: (&str, &io::RepoJobSite),
    job_api: &Api<Job>,
    names: (&str, &str, &str),
    verification: &Verification,
    tier: VerifyTierKind,
    slot: DateTime<Utc>,
    repo6: Option<&str>,
) -> Result<VerifyStepResult> {
    let (policy_name, job_name, cell_key) = names;
    let (namespace, site) = place;
    let uid = config.uid().unwrap_or_default();
    let in_flight = |outcome| VerifyStepResult {
        requeue: Some(REQUEUE_RUNNING),
        deep_active: tier == VerifyTierKind::Deep,
        outcome,
    };
    // The deep tier's single-flight is member-AGNOSTIC but tier-SCOPED
    // ([`job_blocks_cell`](super::job_blocks_cell)): that is what makes deep members sequential ACROSS
    // reconciles and operator restarts rather than only within one pass, while
    // an unrelated member's short QUICK run never defers the drill.
    if has_active_verify_job(
        job_api,
        (site, &uid),
        policy_name,
        repo6,
        tier,
        target.member_tag,
    )
    .await?
    {
        return Ok(in_flight(VerifyCellOutcome::Held));
    }
    // #892: the pre-flight runs BEFORE the cell asks for a slot. Everything
    // in it can fail for a reason only a human clears (a credential Secret
    // that is not there, a namespace that has not opted in to privileged
    // movers); a cell that failed it while holding a slot or a queue place
    // would be admitted first, fail, and take its place back on every poll,
    // with every other cell of the repository waiting behind it.
    let pool_key = verify_pool_key(target.repo);
    let prepared = match prepare_verify_job(
        config,
        ctx,
        target,
        (namespace, site),
        policy_name,
        job_name,
        verification,
        tier,
        slot,
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(err) => {
            // It may have queued on an earlier pass, before the pre-flight
            // started failing: that place goes too.
            ctx.verify_admissions.withdraw(&pool_key, cell_key);
            return Err(err);
        }
    };
    // The per-repository verify cap, across every policy. After the
    // single-flight check (a held cell never takes a queue position it cannot
    // use) and the pre-flight, and before the apply, which is all the
    // reservation covers.
    let request = crate::pool::VerifyRequest {
        pool_key: &pool_key,
        cell_key,
        job_key: &crate::pool::job_key(site.namespace(namespace), job_name),
        due: slot,
    };
    let cap =
        kopiur_api::consts::effective_max_concurrent_verify_jobs(target.repo.concurrency.as_ref());
    let slot_guard = match crate::pool::admit_verify(ctx, &request, cap).await? {
        crate::pool::VerifyAdmission::Uncapped => None,
        crate::pool::VerifyAdmission::Admitted(guard) => Some(guard),
        crate::pool::VerifyAdmission::Queued { live, cap, ahead } => {
            tracing::debug!(
                policy = %policy_name,
                ?tier,
                live,
                cap = cap.get(),
                ahead,
                slot = %slot.to_rfc3339(),
                "verification queued: the repository's verify cap is full"
            );
            return Ok(queued_result(namespace, policy_name, tier, live, cap));
        }
    };
    apply_under_slot(
        ctx,
        site.namespace(namespace),
        job_name,
        &prepared,
        slot_guard,
    )
    .await?;
    tracing::info!(
        policy = %policy_name,
        ?tier,
        repo = target.repo_key.as_deref().unwrap_or("<single>"),
        member = target.member_tag.unwrap_or("<single>"),
        source_path = target.source_path.unwrap_or("<identity-derived>"),
        slot = %slot.to_rfc3339(),
        "spawned verification Job"
    );
    Ok(in_flight(VerifyCellOutcome::Spawned))
}
