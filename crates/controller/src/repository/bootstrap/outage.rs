//! The breaker's sensor paths for a failed bootstrap Job, once for both
//! repository kinds: a strict connect that hit a backend outage on a
//! once-bootstrapped repository, and a health-probe Job's own failure.

use kube::runtime::controller::Action;

use kopiur_api::RepositoryPhase;
use kopiur_api::repository::ServerConnectInputs;

use super::BootstrapScope;
use super::attempt::note_failed_attempt;
use crate::error::Result;
use crate::health;
use crate::io;
use crate::repository::shared::RepoObject;
use crate::repository::status;

/// The Event of a failed probe. A refusal by a kopia server trips the breaker at once, and
/// the recorder folds both Events into the first, so what kopia said has to be in this one.
fn alert_note(alert: &str, failure: &io::BootstrapFailure) -> String {
    match failure.refusal_detail() {
        Some(detail) => format!("{alert} Last error: {detail}"),
        None => alert.to_string(),
    }
}

/// The Event of a tripped breaker.
fn trip_note(kind: health::ProbeFailureKind, failure: &io::BootstrapFailure) -> String {
    let detail = failure.refusal_detail();
    format!(
        "{} Last error: {}",
        health::breaker_open_message(kind),
        detail.unwrap_or_else(|| failure.condition_message())
    )
}

/// The strict-verdict reroute (#345 M4): a failed strict bootstrap whose verdict
/// is a retryable backend outage on a once-bootstrapped `Repository`
/// ([`io::BootstrapFailure::retryable_outage_for_bootstrapped`]) recycles the
/// Job and retries as `Degraded` instead of parking terminal `Failed` — and
/// feeds the SAME unified backend sensor the probe path uses
/// ([`health::reconcile_probe_failure`]), so `consecutiveProbeFailures` keeps
/// climbing across probe AND strict connect failures (the outage-duration
/// counter, and the M6 gauge's source). The streak increments once per real
/// retry completion (Job-completion-driven, ~one per backoff cycle — not a hot
/// loop). Requeues on [`health::strict_retry_backoff`]; the launch-side
/// [`health::strict_retry_holdoff`] in [`super::launch::bootstrap_via_mover`] is what actually
/// enforces the cadence against watch-triggered reconciles.
pub(crate) async fn recycle_bootstrap_outage<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    job_name: &str,
    failure: &io::BootstrapFailure,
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
    let kind = health::probe_failure_kind(failure);
    let now = chrono::Utc::now().to_rfc3339();
    let existing = repo.conditions();
    let threshold = kind.failure_threshold(
        kopiur_api::repository::RepositoryHealthProbeSpec::effective_failure_threshold(
            repo.spec_health(),
        ),
    );
    // A strict connect failure is a SENSOR TICK, not an automatic phase flip:
    // the unified sensor folds BackendReachable + the streak, and the SAME
    // `breaker_verdict` as the probe path decides the phase. Below the
    // threshold (or under `onFailure: Alert`) the repository stays `Ready` —
    // hard-coding `Degraded` here bypassed the threshold, broke the Alert
    // contract, and skipped the trip metric/event, since the reverify-nudged
    // strict retry (not the probe timer) is the dominant real-world path into
    // the breaker (found by the repo_breaker e2e: trips_total stayed 0).
    let upd = health::reconcile_probe_failure(
        &existing,
        repo.any().health(),
        kind,
        threshold,
        &now,
        repo.meta().generation,
    );
    let verdict = health::breaker_verdict(
        upd.health.consecutive_probe_failures.unwrap_or(0),
        threshold,
        kopiur_api::repository::RepositoryHealthProbeSpec::effective_on_failure(repo.spec_health()),
    );
    let p =
        health::probe_failure_phase(verdict, kind, status::probe_aware_reconcile_interval(repo));
    // Only an OPEN verdict records the failed re-bootstrap on `Bootstrapped`
    // (the recycle discipline); while the verdict keeps the repository `Ready`,
    // the `BackendReachable` sensor condition alone carries the story — a
    // `Ready` phase with `Bootstrapped=False` would contradict itself.
    let conditions = if p.opened {
        io::upsert_condition(
            &upd.conditions,
            crate::consts::REPOSITORY_BOOTSTRAPPED_CONDITION,
            false,
            reason,
            &failure.condition_message(),
            repo.meta().generation,
        )
    } else {
        upd.conditions.clone()
    };
    let conditions = io::set_ready(
        &conditions,
        repo.meta().generation,
        io::ready_outcome_for_phase(&p.phase),
        p.ready_reason,
        p.ready_message,
    );
    let current = repo.status_json();
    let mut patch = serde_json::json!({
            "phase": p.phase_str,
            "backend": backend.kind_str(),
            "observedGeneration": repo.meta().generation,
            // Explicit-null patch (never `upd.health` directly): the merge must
            // retire `probeAttemptAt` — see `finalize_probe_failure`.
            "health": health::probe_failure_health_patch(&upd.health),
            "conditions": conditions,
    });
    note_failed_attempt(&mut patch, attempted);
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), patch).await?;
    // The unified sensor's own alert (threshold crossing / reason change) is
    // already once-per-episode by construction.
    if let Some(w) = upd.event {
        ctx.metrics.inc_health_probe_failure(repo, kind.label());
        if wrote {
            let note = alert_note(&w.message, failure);
            io::publish_warning_event(ctx, repo, w.reason, w.action, &note).await;
        }
    }
    // The breaker-trip Event + metric + the class Event (volatile stderr
    // detail) fire on the Open TRANSITION only — the streak++ makes `wrote`
    // true on EVERY retry, so gating on `wrote` alone would publish once per
    // cycle for a multi-day outage.
    if p.opened && wrote && repo.any().phase() != Some(&RepositoryPhase::Degraded) {
        failure.publish(ctx, &io::event_ref(repo), name).await;
        ctx.metrics.inc_breaker_trip(repo, kind.label());
        io::publish_warning_event(
            ctx,
            repo,
            health::breaker_reason(kind),
            health::breaker_action(kind),
            &trip_note(kind, failure),
        )
        .await;
        tracing::warn!(
            repo = %name,
            reason,
            repo_kind = R::KIND_STR,
            "backend outage; repository marked Degraded, bootstrap will retry"
        );
    }
    let streak = upd.health.consecutive_probe_failures.unwrap_or(1);
    // Open: hop straight back into the strict retry loop, whose launch cadence
    // `strict_retry_holdoff` governs. StayReady: the probe timer / reverify
    // nudges drive the next sensor tick on `p.requeue`'s steady cadence; the
    // backoff keeps a floor under a rapid retry storm either way.
    let requeue = if p.opened {
        health::strict_retry_backoff(streak.saturating_sub(1))
    } else {
        p.requeue
    };
    Ok(Action::requeue(requeue))
}

/// Health-probe failure on an already-`Ready` `Repository` — the breaker's
/// sensor path. Folds the debounced `BackendReachable` condition + (on a
/// transition) a Warning event + metric, deletes the consumed Job, and applies
/// [`health::breaker_verdict`] to the post-fold streak:
///
/// * `StayReady` (below the threshold, or `onFailure: Alert`) — the phase stays
///   `Ready` (set explicitly so a stray `Initializing`/`Degraded` from an
///   earlier path self-heals) and backups keep running: alert-only, the
///   pre-#345 contract.
/// * `Open` (threshold crossed under the default `Degrade`) — the phase moves
///   to `Degraded`, pausing backups/maintenance/replication until a connect
///   succeeds; a stray `Degraded` must then NOT self-heal to `Ready` (only a
///   successful connect closes the breaker, via `health::success_fold`).
///
/// NEVER auto-recreates, under either verdict.
pub(crate) async fn finalize_probe_failure<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    job_name: &str,
    failure: &io::BootstrapFailure,
    attempted: Option<&ServerConnectInputs>,
) -> Result<Action> {
    let BootstrapScope {
        ctx,
        repo,
        name,
        job_ns,
        api,
        ..
    } = s;
    let kind = health::probe_failure_kind(failure);
    let existing = repo.conditions();
    let now = chrono::Utc::now().to_rfc3339();
    let threshold = kind.failure_threshold(
        kopiur_api::repository::RepositoryHealthProbeSpec::effective_failure_threshold(
            repo.spec_health(),
        ),
    );
    let upd = health::reconcile_probe_failure(
        &existing,
        repo.any().health(),
        kind,
        threshold,
        &now,
        repo.meta().generation,
    );
    let verdict = health::breaker_verdict(
        upd.health.consecutive_probe_failures.unwrap_or(0),
        threshold,
        kopiur_api::repository::RepositoryHealthProbeSpec::effective_on_failure(repo.spec_health()),
    );
    // The phase/conditions/requeue the verdict dictates — the pure, tested
    // `health::probe_failure_phase` mapping (StayReady self-heals a stray phase
    // back to Ready; Open writes the byte-stable breaker message and must NOT
    // self-heal — only a successful connect closes the breaker).
    let p =
        health::probe_failure_phase(verdict, kind, status::probe_aware_reconcile_interval(repo));
    // Layer the kstatus conditions on top (issue #245) so their
    // observedGeneration stays current; the probe detail rides the
    // `BackendReachable` condition already folded into `upd.conditions`.
    let conditions = io::set_ready(
        &upd.conditions,
        repo.meta().generation,
        io::ready_outcome_for_phase(&p.phase),
        p.ready_reason,
        p.ready_message,
    );
    let current = repo.status_json();
    let mut patch = serde_json::json!({
            "phase": p.phase_str,
            // NOT `upd.health` directly: every field is `skip_serializing_if =
            // "Option::is_none"`, so the typed `None` for `probeAttemptAt` would be
            // ELIDED from this merge patch and the launch stamp would survive — leaving
            // the repo stuck `AwaitingResult` and making the next finished Job read as a
            // probe. `probe_failure_health_patch` emits the explicit RFC 7386 null.
            "health": health::probe_failure_health_patch(&upd.health),
            "conditions": conditions,
    });
    note_failed_attempt(&mut patch, attempted);
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), patch).await?;
    if let Some(w) = upd.event {
        ctx.metrics.inc_health_probe_failure(repo, kind.label());
        if wrote {
            let note = alert_note(&w.message, failure);
            io::publish_warning_event(ctx, repo, w.reason, w.action, &note).await;
            tracing::warn!(repo = %name, reason = w.reason, repo_kind = R::KIND_STR, "repository health probe raised an alert");
        }
    }
    // The breaker-trip Event + metric fire on the Open TRANSITION only (guarded
    // by `wrote` + the prior phase from the pre-reconcile object, matching the
    // event-on-transition discipline — a re-confirmed open never repeats them).
    // The Event carries the volatile last-error detail the byte-stable
    // condition message deliberately omits.
    if p.opened && wrote && repo.any().phase() != Some(&RepositoryPhase::Degraded) {
        ctx.metrics.inc_breaker_trip(repo, kind.label());
        io::publish_warning_event(
            ctx,
            repo,
            health::breaker_reason(kind),
            health::breaker_action(kind),
            &trip_note(kind, failure),
        )
        .await;
        tracing::warn!(repo = %name, probe_kind = kind.label(), repo_kind = R::KIND_STR, "repository marked Degraded: backend failed past failureThreshold");
    }
    // A probe consumes its Job exactly once, under either verdict; the requeue
    // is the steady probe cadence (StayReady) or the short hop into the strict
    // retry loop (Open — `health::strict_retry_holdoff` then governs it).
    status::delete_bootstrap_job(ctx, job_ns, job_name).await?;
    Ok(Action::requeue(p.requeue))
}
