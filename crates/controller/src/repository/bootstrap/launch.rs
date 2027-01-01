//! The bootstrap LAUNCH decision, once for both repository kinds: plan the
//! pass (reverify nudge, create gate, seed plan, health probe), reflect an
//! existing Job (stale recycle, progress, finalize), park the steady state, and
//! otherwise hand off to [`super::launch_job`] to build and apply a fresh Job.

use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use kube::Api;
use kube::runtime::controller::Action;

use kopiur_api::RepositoryPhase;
use kopiur_api::backend::Backend;
use kopiur_api::common::CatalogBounds;

use super::BootstrapScope;
use super::attempt::{EarlyConnect, attempted_inputs, inputs_changed, live_inputs};
use super::finished_job::read_finished_job;
use super::launch_job::{LaunchPlan, launch_job};
use super::server::FreshConnect;
use crate::catalog;
use crate::context::Context;
use crate::error::Result;
use crate::health;
use crate::io;
use crate::repository::shared::RepoObject;
use crate::repository::status;

/// Drive the mover-Job bootstrap state machine: launch the Job, then on each
/// reconcile reflect its progress (`Initializing` → `Ready`/`Failed`), reading the
/// result the mover wrote into the work-spec ConfigMap. Used for object stores AND
/// for volume-backed filesystem repos (PVC / inline NFS) of both kinds — neither
/// is reachable from the controller in-process. A filesystem backend's repo
/// volume is mounted read-write so the mover can create/connect the repository.
pub(crate) async fn bootstrap_via_mover<R: RepoObject>(
    ctx: &Context,
    repo: &R,
    name: &str,
    api: &Api<R>,
    backend: &Backend,
) -> Result<Action> {
    // "discovery" (not "bootstrap"): the FIRST run does bootstrap the
    // repository, but every later run of this Job is a catalog re-scan — the
    // name follows the recurring purpose users actually see. Resolved against a
    // pre-#547 uncapped name still in flight, so an upgrade never double-launches.
    // The Job + its result ConfigMap live in the repository's own namespace, or —
    // cluster-scoped — the credential Secret's (`RepoObject::job_namespace`).
    let job_ns = repo.job_namespace(ctx)?;
    let job_ns = job_ns.as_str();
    let s = BootstrapScope {
        ctx,
        repo,
        name,
        job_ns,
        api,
        backend,
    };
    let route = repo.any().route()?;
    let job_name = io::discovery_job_name_in_use(&ctx.client, job_ns, name).await?;
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), job_ns);

    // Honor a reverify request (ORs into the recycle/create gates below),
    // stamping the token at create time as the loop guard: on a `Ready`
    // repository a `Snapshot`'s nudge forces a strict re-connect; on a terminally
    // `Failed` one a token stamped after the failure is the human's retry button
    // (#830) — the parked terminal Job is recycled below and one fresh STRICT
    // bootstrap runs (`probe_run`/`probe_style_launch` are false off `Ready`), so
    // a repeat failure parks `Failed` again, visibly.
    let reverify_token = repo.reverify_token();
    let prior_phase = repo.any().phase();
    let already_ready = prior_phase == Some(&RepositoryPhase::Ready);
    let reverify_request = catalog::reverify_request(
        reverify_token,
        repo.status_last_reverify_at(),
        prior_phase,
        catalog::stalled_since(repo.any().conditions()).as_deref(),
    );
    if reverify_request == catalog::ReverifyRequest::RetryTerminal {
        tracing::info!(
            repo = %name,
            repo_kind = R::KIND_STR,
            "retrying a terminally-Failed repository on a fresh reverify-requested-at token"
        );
    }
    let reverify = reverify_request.forces_run();

    // Backend health probe (`spec.health.probe`, default-on). A repo that has
    // reached `Ready` carries a pinned `uniqueId`; a probe re-runs the bootstrap as
    // a pure connect (Part A forces `auto_create=false`), and the result is
    // interpreted as a probe: the outcome surfaces as the `BackendReachable`
    // condition, and what happens to the phase past `failureThreshold` is the
    // `onFailure` policy — `Alert` stays `Ready` (backups keep running); the
    // default `Degrade` opens the circuit breaker to `Degraded`, pausing
    // backups/maintenance/replication until a connect succeeds (see
    // `finalize_probe_failure`).
    let bootstrapped_before = repo.any().bootstrapped();
    // #380: `spec.seed` is armed ONLY while this repository has never been
    // initialized (`status.uniqueId` unset) — so every routine connect, every
    // health probe and every catalog re-scan of a live repository carries no
    // seed and keeps its 120s deadline. `resume` comes from the durable
    // seed-attempt marker and nothing else: a repository with no marker is an
    // ordinary ADOPTION of a backend somebody else initialized, and must keep
    // the no-clobber `AlreadyInitialized` no-op.
    // #435, computed once per pass because a re-initialize ack is the THIRD kind
    // of new input (spec edit, credential edit, ack) and, unlike the other two,
    // changes no field the reconciler already watches for staleness: annotating
    // bumps neither `metadata.generation` nor the Secret's `resourceVersion`.
    let pinned_unique_id = repo.pinned_unique_id();
    let pinned_unique_id = pinned_unique_id.as_deref();
    let create_gate = health::create_gate_for(
        &route,
        repo.any().create_enabled(),
        pinned_unique_id,
        repo.reinit_ack_raw(),
    );
    // The VALID ack: stamped on any Job this pass launches, and compared against
    // the stamp on a Job it finds (`stale_bootstrap_job`).
    let launch_reinit_ack = super::valid_reinit_ack(create_gate, pinned_unique_id);
    // "The human asked for a deliberate re-initialize, and this repository is not
    // currently healthy." The `phase != Ready` half is load-bearing: on a Ready
    // repository a standing ack must be a complete no-op, never a nudge that
    // converts the gentle health probe into a strict bootstrap — which would flip
    // the phase and bypass the "a probe NEVER rebinds identity" guard.
    //
    // Deliberately NOT ANDed into `probe_run`/`probe_style_launch` below: both are
    // already false off-`Ready`, so the ack'd launch is naturally strict
    // (`probe_only = false`), which is what makes `finalize_bootstrap` pin the
    // NEW `result.unique_id` instead of keeping the old one.
    //
    // Wave 2, finding 1a — the second lock: the ack acts only while the parked
    // verdict is the wiped-repository one (`RepositoryReinitializeBlocked`, or
    // the breaker's `RepositoryVanished`). `launch_reinit_ack` itself stays
    // verdict-blind on purpose: it is the Job STAMP `stale_bootstrap_job`
    // compares, and must keep matching a running acked Job after its launch
    // rewrote the conditions.
    let arming = health::reinit_ack_arming(repo.any().conditions());
    let reinit_requested =
        health::reinit_requested(already_ready, launch_reinit_ack.is_some(), &arming);
    // Create permission is the PHASE-GATED decision, never the raw gate. Reading
    // it off `create_gate` was review C1: a `Ready` repository with a standing
    // valid ack shipped `auto_create: true` on its ordinary probe, and a probe is
    // a full bootstrap in the mover (`probe_only` gates only the catalog listing),
    // so a wipe under that ack was silently re-created — and re-pinned the OLD id,
    // leaving the ack armed forever.
    let effective_create = health::effective_create(create_gate, reinit_requested);
    // #380 + #435: arm / resume / clear, decided together by one pure fn so the
    // ack'd-pass behavior is testable and cannot drift between the two kinds.
    let seed_plan = crate::repo_seed::reinit_seed_plan(
        repo.any().spec_seed(),
        pinned_unique_id,
        repo.any().seed(),
        reinit_requested,
    );
    let seed_armed = seed_plan.armed;
    let probe_enabled =
        kopiur_api::repository::RepositoryHealthProbeSpec::enabled(repo.spec_health());
    let probe_attempt_at = repo.any().health().and_then(|h| h.probe_attempt_at.clone());
    // The effective bootstrap-Job deadline under escalation (#414): the spec
    // base, doubled per consecutive DEADLINE-killed attempt (status-derived).
    // Computed once, before the Job fetch, and used for BOTH the Job's
    // `activeDeadlineSeconds` and the probe-attempt window below — the streak
    // only grows between a launch and its poll, so the attempt window only
    // ever widens relative to the running Job's real deadline (never the
    // #273-class undercut).
    let bootstrap_deadline_secs = health::escalated_bootstrap_deadline(
        health::bootstrap_deadline_seconds(
            repo.spec_bootstrap()
                .and_then(|b| b.failure_policy.as_ref())
                .and_then(|fp| fp.active_deadline_seconds),
        ),
        health::timeout_streak(
            repo.any().conditions(),
            repo.any()
                .health()
                .and_then(|h| h.consecutive_probe_failures)
                .unwrap_or(0),
        ),
    );
    let spec_changed = repo.meta().generation != repo.any().observed_generation();
    // Behind a kopia server: an acknowledged URL and a changed login are news too, and
    // neither shows in the generation.
    let live = live_inputs(s, &route).await?;
    let fresh = FreshConnect::decide(
        &route,
        repo.any().observed_id().as_ref(),
        repo.any().resolved_credential_version(),
        live.as_ref().and_then(|l| l.credential_version.as_deref()),
    );
    let EarlyConnect {
        wanted: early,
        wait: early_wait,
    } = EarlyConnect::decide(
        repo.any().health(),
        fresh,
        live.as_ref(),
        chrono::Utc::now(),
    );
    let probe = health::probe_action(
        already_ready,
        bootstrapped_before,
        // The check of a changed password awaits its result like a probe, also when
        // probes are off.
        probe_enabled || (fresh.needed() && probe_attempt_at.is_some()),
        repo.any().health().and_then(|h| h.last_probe_at.as_deref()),
        probe_attempt_at.as_deref(),
        kopiur_api::repository::RepositoryHealthProbeSpec::effective_interval(repo.spec_health()),
        health::probe_attempt_timeout(bootstrap_deadline_secs),
        chrono::Utc::now(),
    );
    // This finished Job IS the probe's own result (we launched it and stamped
    // `probeAttemptAt`): interpret it gently (the sensor path — `Ready` under Alert
    // or below the threshold, the breaker's `Degraded` past it) and consume it
    // exactly once (`finalize_bootstrap` deletes it). Keying on `awaits_result()`
    // rather than on `probe_enabled` alone is what stops a Job left behind by a
    // STRICT launch from being re-read as a probe — which used to fabricate
    // `lastHealthyAt` from a connect no probe requested and, worse, route a genuine
    // bootstrap failure into `finalize_probe_failure` (which writes `phase: Ready`
    // in its StayReady arm), silently resurrecting a terminally-`Failed` repository.
    // `!reverify`/`!spec_changed`: those are real re-bootstraps of new config and keep
    // the strict `Failed`-on-error semantics; they are never downgraded to an alert.
    let probe_run =
        probe.awaits_result() && !spec_changed && !reverify && fresh.runs_beside_backups();
    // The LAUNCH-side twin of `probe_run`: this launch is a probe-style re-run, so
    // (a) don't flip the phase to `Initializing` (that would fail the
    // `repository_ready` gate and pause backups) and (b) stamp `probeAttemptAt` so the
    // result is recognised as a probe when it lands.
    // A changed password is checked the same way, also when probes are off.
    let probe_style_launch = (probe_enabled || fresh.needed())
        && bootstrapped_before
        && already_ready
        && !reverify
        && !spec_changed
        && fresh.runs_beside_backups();

    if let Some(job) = job_api.get_opt(&job_name).await? {
        // A terminal Job launched for an OLDER generation is stale evidence:
        // its result describes a spec the user has since edited (e.g. fixing a
        // wrong credential ref on a terminally-`Failed` repository). Recycle it
        // immediately so the next pass launches a fresh bootstrap for the live
        // spec — without this, `bootstrap_recycle_due`'s `!phase_is_ready`
        // short-circuit re-reads the same failed result until the Job's TTL
        // (up to an hour of spurious `Failed`). Comparing the JOB's stamped
        // generation (not `observedGeneration`) is what keeps this
        // livelock-free: the replacement Job carries the current generation,
        // so its own result — success OR failure — is always consumed.
        let attempted = attempted_inputs(&route, job.metadata.annotations.as_ref());
        let outdated = inputs_changed(attempted.as_ref(), live.as_ref());
        if crate::snapshot::job_terminal_state(&job).is_some()
            && super::stale_bootstrap_job(
                job.metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(crate::consts::BOOTSTRAP_GENERATION_ANNOTATION))
                    .map(String::as_str),
                repo.meta().generation,
                job.metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(crate::consts::BOOTSTRAP_REINIT_ACK_ANNOTATION))
                    .map(String::as_str),
                launch_reinit_ack,
            )
        {
            tracing::info!(
                repo = %name,
                stamped_ack = ?job
                    .metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(crate::consts::BOOTSTRAP_REINIT_ACK_ANNOTATION)),
                live_ack = ?launch_reinit_ack,
                repo_kind = R::KIND_STR,
                "replacing a stale finished bootstrap Job (older generation, or new \
                 allow-reinitialize ack)"
            );
            io::delete_mover_run(&ctx.client, job_ns, &job_name).await?;
            return Ok(Action::requeue(Duration::from_secs(5)));
        }
        return match io::mover_job_terminal(&job) {
            // Still running: surface progress and poll. A catalog-refresh
            // re-run of an already-Ready repo keeps its phase — flapping
            // Ready→Initializing every refresh would be pure status churn —
            // and a Degraded repo's strict retry keeps `Degraded` for the same
            // reason (`health::launch_phase`, audit 3d): the breaker retries on
            // a cycle, so Degraded↔Initializing flapping would break any
            // phase-keyed alert or gauge.
            None => {
                if !already_ready {
                    io::patch_status(
                        api,
                        name,
                        serde_json::json!({ "phase": health::launch_phase(prior_phase), "backend": backend.kind_str() }),
                    )
                    .await?;
                }
                // #380: a seeding Job in flight gets the `Seeded=False`/`Seeding`
                // progress condition, so anything reading this repository can say
                // "seeding" rather than "stuck at Pending" — a first seed copies a
                // whole repository and legitimately runs for hours. Its own guarded
                // write on a FRESH read (the patch above replaces nothing, but a
                // conditions write replaces the whole array, and the cached object
                // may predate the launch patch).
                if seed_armed {
                    status::write_seeding_condition(repo, api, name).await?;
                }
                Ok(Action::requeue(Duration::from_secs(15)))
            }
            // Complete or backoff-exhausted: read the structured result — unless
            // the result is stale (catalog refresh due, the spec changed, or a health
            // probe is due) since it was taken: then recycle the Job so the next
            // reconcile re-runs the bootstrap for a FRESH connect. `probe.launches()`
            // is essential — without it the first probe would re-read the lingering
            // first-bootstrap result and report healthy without ever re-connecting.
            // It is deliberately `launches()`, NOT "a probe is enabled": once we have
            // launched the probe's own Job, `probe_action` returns `AwaitingResult` and
            // this arm stands down so `finalize_bootstrap` can consume it. Recycling
            // then too is the #273 livelock — it destroys the very result that would
            // have stamped `lastProbeAt` and cleared the gate.
            Some(terminal) => {
                let interval = CatalogBounds::effective_refresh_interval(repo.spec_catalog());
                let recycle_due = reverify
                    || probe.launches()
                    || catalog::bootstrap_recycle_due(
                        already_ready,
                        repo.meta().generation,
                        repo.any().observed_generation(),
                        repo.last_refresh_at(),
                        // The Job's completionTime: the timer arm may only
                        // recycle a result finalize has already consumed.
                        job.status
                            .as_ref()
                            .and_then(|s| s.completion_time.as_ref())
                            .map(|t| t.0.to_string())
                            .as_deref(),
                        interval,
                        CatalogBounds::periodic_refresh_enabled(repo.spec_catalog()),
                        repo.scan_requested_token(),
                        repo.scan_requested_honored(),
                        repo.scan_requested_attempt_at(),
                        kopiur_api::consts::DEFAULT_CATALOG_REFRESH_INTERVAL,
                        chrono::Utc::now(),
                    );
                // While a fresh connect to a kopia server is wanted, this may be its
                // result, which nobody has read yet: record it before anything replaces
                // the Job. Otherwise a Secret that changes faster than a Job runs would
                // keep every result from being seen.
                if recycle_due && !outdated && !fresh.needed() {
                    tracing::debug!(repo = %name, "recycling finished bootstrap Job for a catalog refresh");
                    io::delete_mover_run(&ctx.client, job_ns, &job_name).await?;
                    return Ok(Action::requeue(Duration::from_secs(5)));
                }
                let read = read_finished_job(
                    s,
                    &job_name,
                    &job,
                    terminal,
                    probe_run,
                    seed_armed,
                    attempted.as_ref(),
                )
                .await?;
                let Some(action) = read else {
                    return Ok(Action::requeue(Duration::from_secs(5)));
                };
                // Now that it is recorded, a Job that logged in with something else than
                // a kopia server would see now may make room for the next one.
                let replace = match (outdated, early_wait) {
                    (true, Some(wait)) => return Ok(Action::requeue(wait)),
                    (true, None) => true,
                    (false, _) => recycle_due,
                };
                if replace {
                    tracing::info!(repo = %name, repo_kind = R::KIND_STR, "replacing a finished bootstrap Job that was read");
                    io::delete_mover_run(&ctx.client, job_ns, &job_name).await?;
                    return Ok(Action::requeue(Duration::from_secs(5)));
                }
                Ok(action)
            }
        };
    }

    // No Job: it either never ran, or the kube TTL controller reaped the finished
    // one (`ttlSecondsAfterFinished`). An already-Ready repo only re-creates it
    // when a re-run is actually warranted (`bootstrap_create_due`: catalog refresh
    // due, or spec changed) — re-creating unconditionally would pin the refresh
    // cadence to the Job TTL instead of `catalog.refreshInterval`. Hoisted into a
    // variable because it also decides `probe_only` below (#414): a launch driven
    // by catalog work must run the full mover, never the cheap probe mode.
    let catalog_create_due = catalog::bootstrap_create_due(
        already_ready,
        repo.meta().generation,
        repo.any().observed_generation(),
        repo.last_refresh_at(),
        CatalogBounds::effective_refresh_interval(repo.spec_catalog()),
        CatalogBounds::periodic_refresh_enabled(repo.spec_catalog()),
        repo.scan_requested_token(),
        repo.scan_requested_honored(),
        repo.scan_requested_attempt_at(),
        kopiur_api::consts::DEFAULT_CATALOG_REFRESH_INTERVAL,
        chrono::Utc::now(),
    );
    let fresh_due = fresh.needed() && early_wait.is_none();
    if !(reverify || probe.launches() || catalog_create_due || fresh_due) {
        // The STEADY STATE of a Ready mover-bootstrapped repo
        // (`bootstrap_create_due` is true for any non-Ready phase, so nothing
        // pre-bootstrap reaches here).
        let action = super::steady::steady_state_pass(s).await?;
        return Ok(match early_wait.filter(|_| fresh.needed()) {
            Some(wait) => Action::requeue(wait),
            None => action,
        });
    }

    // Breaker retry backoff (#345 M4): while `Degraded` with a recorded failure
    // streak, hold the strict-retry relaunch until the exponential backoff since
    // the last failed connect has elapsed. The finalize's own backoff requeue
    // cannot bound Job churn alone — its status patch (streak++) re-triggers
    // this reconciler through the primary watch immediately, and
    // `bootstrap_create_due` is unconditionally true for any non-Ready phase —
    // so this launch-side gate is what makes `strict_retry_backoff` real. A
    // spec change bypasses it: the user changed config (e.g. fixed the
    // endpoint) and expects an immediate retry. So does whatever a kopia server's answer
    // depends on: the login's password, an acknowledged URL, the CA bundle. The attempt
    // that follows records them if it fails, so the same again is held. A fresh connect
    // that keeps failing while the phase stays `Ready` (`onFailure: Alert`) is held the
    // same way.
    if !spec_changed
        && !(early && early_wait.is_none())
        && let Some(remaining) = health::strict_retry_holdoff(
            prior_phase == Some(&RepositoryPhase::Degraded) || fresh.needed(),
            repo.any()
                .health()
                .and_then(|h| h.consecutive_probe_failures)
                .unwrap_or(0),
            repo.any().health().and_then(|h| h.last_probe_at.as_deref()),
            chrono::Utc::now(),
        )
    {
        let early_turn = early_wait.filter(|_| early).unwrap_or(remaining);
        return Ok(Action::requeue(remaining.min(early_turn)));
    }

    // Upgrade shim for the `{name}-bootstrap` → `{name}-discovery` rename: the
    // Job name is the lookup key, so a previous operator version's Job is
    // invisible to the match above. Reap it here — reached only when we are
    // about to create the renamed Job — and hold off creating the successor
    // until the legacy Job is fully GONE (foreground delete keeps it visible
    // while its pod terminates), so two movers never run against this
    // repository concurrently mid-upgrade. The scan-request attempt stamp only
    // lands with the successor's creation, so the pending token re-fires this
    // path after the requeue. (A finished old Job is TTL-reaped regardless;
    // this covers the in-flight one. Removable once no supported upgrade path
    // predates the rename.)
    if !io::legacy_bootstrap_cleared(
        &ctx.client,
        job_ns,
        name,
        repo.meta().uid.as_deref().unwrap_or_default(),
    )
    .await?
    {
        return Ok(Action::requeue(Duration::from_secs(5)));
    }

    // Whether we are about to launch a Job BECAUSE OF a pending scan-request
    // token (regardless of whatever else also fired the gate above) — used only
    // to stamp `scanRequestAttemptAt` below, the token arm's own rate limit. It
    // never gates anything else, so recomputing it here (rather than plumbing a
    // bool out of `bootstrap_create_due`) is simplest and stays pure.
    let token_driven_scan_request = catalog::scan_requested_due(
        repo.scan_requested_token(),
        repo.scan_requested_honored(),
        repo.scan_requested_attempt_at(),
        kopiur_api::consts::DEFAULT_CATALOG_REFRESH_INTERVAL,
        chrono::Utc::now(),
    );

    launch_job(
        s,
        &job_name,
        LaunchPlan {
            reverify_token,
            prior_phase,
            pinned_unique_id,
            launch_reinit_ack,
            effective_create,
            seed_plan,
            probe_enabled,
            probe_attempt_at: probe_attempt_at.as_deref(),
            bootstrap_deadline_secs,
            probe_style_launch,
            catalog_create_due,
            token_driven_scan_request,
            early,
        },
    )
    .await
}
