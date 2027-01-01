//! The failed arm of a finished bootstrap Job, once for both repository kinds:
//! route the typed failure, then recycle-and-retry as `Degraded` or park
//! terminal `Failed`. The breaker's sensor paths live in [`super::outage`].

use std::time::Duration;

use kube::runtime::controller::Action;

use kopiur_api::RepositoryPhase;
use kopiur_api::repository::ServerConnectInputs;

use super::BootstrapScope;
use super::attempt::note_failed_attempt;
use super::outage::{finalize_probe_failure, recycle_bootstrap_outage};
use crate::error::Result;
use crate::health;
use crate::io;
use crate::repository::shared::RepoObject;
use crate::repository::status;

/// Reflect a FAILED bootstrap Job into the `Repository` status — the failed arm
/// of [`super::finalize::finalize_bootstrap`], exhaustive over the four failure routes:
///
/// * a probe run's own failure → [`finalize_probe_failure`] (the breaker's
///   sensor path);
/// * a result-less Job failure (no backend verdict) → recycle and retry as
///   `Degraded` on the flat 120s cadence, untouched by M4;
/// * a `RepositoryUnavailable` verdict on a once-bootstrapped repo → recycle
///   and retry as `Degraded` through the SAME unified sensor
///   ([`recycle_bootstrap_outage`]) — without this, a breaker-opened `Degraded`
///   repository is overwritten to terminal `Failed` one pass later by its own
///   strict retry;
/// * a `spec.seed` failure (#380) → the SAME recycle arm: all four seed
///   sentinels describe a world that can change, and the relaunch RESUMES the
///   copy (the seed-attempt marker is what makes that legitimate), so the
///   repository converges on its own at the ~120s recycle cadence rather than
///   parking `Failed` for a human. The skew guard and the mover's
///   internal-inconsistency class stay terminal;
/// * everything else → terminal `Failed` (kstatus-Stalled), as before.
pub(crate) async fn finalize_bootstrap_failure<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    job_name: &str,
    failure: io::BootstrapFailure,
    probe_run: bool,
    // #380: whether the launch armed a seed — gates the `kopiur_repository_seed_total`
    // `failed` increment, so a plain backend failure on a seed-less bootstrap
    // never lands on the seed counter.
    seed_armed: bool,
    // What the Job tried to connect to a kopia server with. Every route records it.
    attempted: Option<&ServerConnectInputs>,
) -> Result<Action> {
    let repo = s.repo;
    // Health-probe failure on an already-`Ready` repo: the probe path folds the
    // unified sensor itself (and applies the breaker verdict), so the strict
    // fold below never double-counts a probe Job's failure.
    if probe_run {
        return finalize_probe_failure(s, job_name, &failure, attempted).await;
    }
    let bootstrapped = repo.any().bootstrapped();
    // Route precedence lives in ONE tested place (`BootstrapFailure::route`,
    // outage sensor first) — not in the ordering of `if` arms two hand-copied
    // reconcilers must keep in sync.
    match failure.route(bootstrapped) {
        // A backend-outage verdict (or deadline kill) on a once-bootstrapped
        // repo (#345 M4): recycle and retry as `Degraded`, feeding the unified
        // backend sensor so the failure streak keeps climbing while the
        // breaker is open.
        io::FailureRoute::OutageSensor => {
            recycle_bootstrap_outage(s, job_name, &failure, attempted).await
        }
        // A result-less Job failure carries no backend verdict (mover crashed /
        // evicted / result write hit a down apiserver — the outage incident):
        // recycle the dead Job and retry as `Degraded` instead of parking
        // `Failed` until the Job's TTL reaps it. #415: the retry stamps the
        // failure streak + `lastProbeAt` anchor so `strict_retry_holdoff`
        // re-arms per failure (cadence 120→240→480→960→1800s, not the flat
        // ~2.5-minute metronome of billed cold-cache connects).
        io::FailureRoute::Recycle => {
            recycle_failed_bootstrap(s, job_name, &failure, seed_armed, true, attempted).await
        }
        // A seed failure retries PROMPTLY — flat ~120s cadence, no failure
        // streak, no backoff: the documented DR contract
        // (docs/src/content/docs/scenarios/dr-with-replicated-repository.mdx) keeps seed retries
        // fast because this is the flow you are in on the worst day of the
        // year, and a seeding repository has no probe-health state to pollute.
        io::FailureRoute::SeedRetry => {
            recycle_failed_bootstrap(s, job_name, &failure, seed_armed, false, attempted).await
        }
        io::FailureRoute::Terminal => {
            park_terminal_bootstrap(s, &failure, seed_armed, attempted).await
        }
    }
}

/// The shared recycle-and-retry-as-`Degraded` write for a failed bootstrap
/// ([`io::FailureRoute::Recycle`] / [`io::FailureRoute::SeedRetry`]).
///
/// `stamp_streak` is the #415 lever: the result-less route folds
/// [`health::failure_streak_health`] into the patch (via the explicit-null
/// builder — every health field is `skip_serializing_if`, so only the builder
/// can clear `probeAttemptAt` through a merge patch, #273) and requeues on the
/// exponential [`health::strict_retry_backoff`]; the seed route keeps its flat
/// prompt 120s with no health stamping. With the streak, every cycle is a real
/// status write, so the Event/metric/warn re-gate on the TRANSITION (into
/// `Degraded`, or an escalation changing the `Bootstrapped=False` reason) —
/// without that, a multi-day crash loop publishes a Warning per cycle.
pub(crate) async fn recycle_failed_bootstrap<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    job_name: &str,
    failure: &io::BootstrapFailure,
    seed_armed: bool,
    stamp_streak: bool,
    attempted: Option<&ServerConnectInputs>,
) -> Result<Action> {
    let BootstrapScope {
        ctx,
        repo,
        name,
        job_ns,
        api,
        backend,
    } = s;
    io::delete_mover_run(&ctx.client, job_ns, job_name).await?;
    let reason = failure.reason();
    let conditions = status::bootstrap_condition(repo, false, reason, &failure.condition_message());
    let conditions =
        crate::repo_seed::seed_condition_fold(repo.meta().generation, failure, &conditions);
    let conditions = io::set_ready(
        &conditions,
        repo.meta().generation,
        io::ready_outcome_for_phase(&RepositoryPhase::Degraded),
        reason,
        &failure.condition_message(),
    );
    let mut patch = serde_json::json!({
        "phase": "Degraded",
        "backend": backend.kind_str(),
        "observedGeneration": repo.meta().generation,
        "conditions": conditions,
    });
    let mut requeue = Duration::from_secs(120);
    if stamp_streak {
        let now = chrono::Utc::now().to_rfc3339();
        let health = health::failure_streak_health(repo.any().health(), &now);
        requeue = health::strict_retry_backoff(
            health
                .consecutive_probe_failures
                .unwrap_or(1)
                .saturating_sub(1),
        );
        patch["health"] = health::probe_failure_health_patch(&health);
    }
    note_failed_attempt(&mut patch, attempted);
    let current = repo.status_json();
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), patch).await?;
    let transition = if stamp_streak {
        let prior_degraded = repo.any().phase() == Some(&RepositoryPhase::Degraded);
        let prior_reason = repo
            .any()
            .conditions()
            .iter()
            .find(|c| {
                c.type_ == crate::consts::REPOSITORY_BOOTSTRAPPED_CONDITION && c.status == "False"
            })
            .map(|c| c.reason.as_str());
        !prior_degraded || prior_reason != Some(reason)
    } else {
        // Without a streak the guarded write itself identifies the transition.
        true
    };
    if wrote && transition {
        failure.publish(ctx, &io::event_ref(repo), name).await;
        crate::repo_seed::record_seed_failure(
            &ctx.metrics,
            repo.any().spec_seed(),
            repo,
            seed_armed,
        );
        tracing::warn!(
            repo = %name,
            reason,
            repo_kind = R::KIND_STR,
            "bootstrap Job failed; recycled it for retry"
        );
    }
    Ok(Action::requeue(requeue))
}

/// Park a non-retryable bootstrap verdict at terminal `Failed`
/// ([`io::FailureRoute::Terminal`]) — kstatus-Stalled (issue #245) so Flux
/// fails its health check fast instead of hanging until timeout. The guarded
/// write fires the Event + warn only on the real transition (the message is
/// stable, so re-reads are byte-stable no-ops — no hot loop, no Event spam).
pub(crate) async fn park_terminal_bootstrap<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    failure: &io::BootstrapFailure,
    seed_armed: bool,
    attempted: Option<&ServerConnectInputs>,
) -> Result<Action> {
    let BootstrapScope {
        ctx,
        repo,
        name,
        api,
        backend,
        ..
    } = s;
    let reason = failure.reason();
    let conditions = status::bootstrap_condition(repo, false, reason, &failure.condition_message());
    let conditions =
        crate::repo_seed::seed_condition_fold(repo.meta().generation, failure, &conditions);
    let conditions = io::set_ready(
        &conditions,
        repo.meta().generation,
        io::ready_outcome_for_phase(&RepositoryPhase::Failed),
        reason,
        &failure.condition_message(),
    );
    let current = repo.status_json();
    let mut patch = serde_json::json!({
        "phase": "Failed",
        "backend": backend.kind_str(),
        "observedGeneration": repo.meta().generation,
        "conditions": conditions,
    });
    note_failed_attempt(&mut patch, attempted);
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), patch).await?;
    if wrote {
        failure.publish(ctx, &io::event_ref(repo), name).await;
        crate::repo_seed::record_seed_failure(
            &ctx.metrics,
            repo.any().spec_seed(),
            repo,
            seed_armed,
        );
        tracing::warn!(repo = %name, repo_kind = R::KIND_STR, reason, "repository bootstrap failed");
    }
    Ok(Action::requeue(Duration::from_secs(120)))
}
