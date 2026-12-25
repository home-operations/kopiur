//! Health diagnosis: the checks behind `kubectl kopiur doctor` — CRDs,
//! operator and webhook health (including a live admission probe), repository
//! readiness, credential Secrets, blocked/stuck work, recent failures, the
//! latest run outcomes, and recent warnings. Every check lands in a closed enum and produces Pass /
//! Warn / NotPermitted / Fail{what, why, fix}; [`DoctorReport::exit_code`] is 1
//! iff anything failed. A check the caller may not run is
//! [`Outcome::NotPermitted`], carrying each refused request as a typed
//! [`Denial`] — never a crash, and never a marker in a message for a renderer
//! to find (issue #798).
//!
//! Rendering is the caller's job: the CLI prints a text report, a server
//! serializes [`DoctorReport`] as-is.
//!
//! ## Blocked ≠ old (issue #359)
//!
//! The stuck check reads **conditions**, not just phases. A structural gate
//! ([`kopiur_api::gates::STRUCTURAL_GATES`] — a missing namespace opt-in, a
//! missing credential Secret, a held mass-deletion breaker, a schedule wedged
//! on an unreadable run) parks an object at an unremarkable phase and never
//! self-heals, so an age threshold is exactly the wrong instrument: doctor
//! reported all-green for the first hour of a permanent outage. A gate hit is
//! therefore **age-independent**, and its severity comes from the shared
//! registry rather than from anything restated here — a gate the operator
//! grows is one this layer reports with no code change on this side.

mod check;
mod credentials;
mod degrade;
mod failures;
mod format;
mod gates;
mod holders;
mod installation;
mod replications;
mod report;
mod repos;
mod run_outcomes;
mod stuck;
mod waiting;
mod warnings;
mod work;

pub use check::*;
pub use credentials::*;
use degrade::*;
use failures::*;
pub use format::SUMMARY_CAP;
use format::{join_capped, object_label};
use gates::*;
pub use holders::*;
pub use installation::*;
pub use replications::*;
pub use report::*;
pub use repos::*;
pub use run_outcomes::*;
pub use stuck::*;
use waiting::*;
use warnings::check_warnings;
pub use warnings::event_last_seen;
pub use work::*;

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};

use crate::ctx::OpsCtx;

/// What a doctor run needs from its caller: the two windows the age-based
/// verdicts use, plus where the operator runs when the caller already knows.
#[derive(Debug, Clone)]
pub struct DoctorParams {
    /// Treat a Snapshot/Restore non-terminal for longer than this as stuck.
    /// Only the AGE-based verdict uses it — an object parked on a structural
    /// gate is reported immediately, however young it is.
    pub stuck_threshold: std::time::Duration,
    /// How far back a terminal `Failed` Snapshot/Restore counts as a CURRENT
    /// problem (Fail) rather than retained history (Warn).
    pub failure_lookback: std::time::Duration,
    /// The namespace the operator runs in, when the caller already knows it
    /// (an in-cluster server reading `KOPIUR_NAMESPACE`). `None` — what the
    /// CLI passes — searches every namespace by the chart's component labels.
    pub operator_namespace: Option<String>,
    /// Run only these checks. `None` — what `kubectl kopiur doctor` passes —
    /// runs all eleven, exactly as before this field existed.
    ///
    /// This is a **cost** control, not a display filter: [`run_all`] skips the
    /// work an unasked-for check would have done, and the listings a group of
    /// checks shares are skipped when the whole group is unasked-for. A caller
    /// that wants only the failure-bearing checks therefore avoids the
    /// `dryRun` create against the admission chain, the Secret `get` per
    /// credential reference, and the cluster-wide Events list — the three
    /// heaviest reads doctor makes, and the reason a dashboard could not afford
    /// to run it on every visit.
    ///
    /// Checks that were not asked for produce **no row**: an absent row means
    /// "not run", never "passed", and a caller must not read a short report as
    /// a healthy one.
    pub checks: Option<BTreeSet<DoctorCheck>>,
    /// Applied to every Event note a check quotes. An event's note is free text
    /// and can carry what a failing backup printed, so a server that shows it to
    /// other people passes its redaction here. The CLI passes `str::to_string`:
    /// its user can already read the same Events.
    pub event_text: fn(&str) -> String,
}

/// The checks [`list_repos`] feeds. If none is asked for, the repository and
/// cluster-repository listings — and the Secret `get` per credential reference
/// that hangs off them — are skipped entirely.
pub const REPO_BACKED_CHECKS: [DoctorCheck; 3] = [
    DoctorCheck::RepositoriesReady,
    DoctorCheck::CredentialsPresent,
    DoctorCheck::SnapshotReplications,
];

/// The checks [`list_work`] feeds. If none is asked for, the work listings
/// are skipped entirely; otherwise only the kinds the selected checks read are
/// listed ([`work_kinds_for`]).
pub const WORK_BACKED_CHECKS: [DoctorCheck; 3] = [
    DoctorCheck::NoStuckWork,
    DoctorCheck::RecentFailures,
    DoctorCheck::RunOutcomes,
];

impl DoctorParams {
    /// **Pure.** Whether `check` is part of this run. An absent selector means
    /// every check, so the default is unchanged behaviour.
    pub fn wants(&self, check: DoctorCheck) -> bool {
        self.checks
            .as_ref()
            .is_none_or(|selected| selected.contains(&check))
    }

    /// **Pure.** Whether any of `group` is part of this run — the question that
    /// decides whether a shared listing is worth making at all.
    pub fn wants_any(&self, group: &[DoctorCheck]) -> bool {
        group.iter().any(|check| self.wants(*check))
    }
}

/// Push `check`'s result, running `outcome` only if this run asked for it.
///
/// The laziness is the point: the argument is a future built by the caller and
/// awaited here only when the check is selected, so an unasked-for check costs
/// no request. It is a macro rather than a function because a function would
/// have to take the future already constructed, and constructing it is where
/// the borrow of `ctx` — and the reader's expectation that "it did not run"
/// means "it made no request" — lives.
macro_rules! push_if_wanted {
    ($out:expr, $params:expr, $check:expr, $outcome:expr) => {
        if $params.wants($check) {
            $out.push(CheckResult::new($check, $outcome.await));
        }
    };
}

/// The four checks about the installation itself: the CRDs and the operator's
/// own Deployments, plus the live admission probe.
///
/// The webhook Deployment listing answers two checks, so it is made once, and
/// only when at least one of them was asked for.
async fn run_installation_checks(ctx: &OpsCtx, params: &DoctorParams, out: &mut Vec<CheckResult>) {
    let operator_ns = params.operator_namespace.as_deref();
    push_if_wanted!(out, params, DoctorCheck::CrdsInstalled, check_crds(ctx));
    if params.wants(DoctorCheck::ControllerRunning) {
        let (controller, _) = check_deployment(ctx, operator_ns, "controller", true).await;
        out.push(CheckResult::new(DoctorCheck::ControllerRunning, controller));
    }
    if !params.wants(DoctorCheck::WebhookRunning) && !params.wants(DoctorCheck::WebhookAdmits) {
        return;
    }
    let (webhook, webhook_installed) = check_deployment(ctx, operator_ns, "webhook", false).await;
    if params.wants(DoctorCheck::WebhookRunning) {
        out.push(CheckResult::new(DoctorCheck::WebhookRunning, webhook));
    }
    // The `dryRun` create: a write verb through the whole admission chain, and
    // an audit entry, on every run that asks for it. Nothing else here reaches
    // it, which is why a caller that skips this check skips a real cost.
    push_if_wanted!(
        out,
        params,
        DoctorCheck::WebhookAdmits,
        check_webhook_admission(ctx, webhook_installed)
    );
}

/// The three checks off one repository listing. Returns without listing
/// anything when none of them was asked for — which also skips
/// `check_credentials`' Secret `get` per credential reference, the O(fleet)
/// read in this file.
///
/// Hands back what it listed, empty when it listed nothing, so the work checks
/// need not read the same repositories again.
async fn run_repo_checks(
    ctx: &OpsCtx,
    params: &DoctorParams,
    out: &mut Vec<CheckResult>,
) -> Vec<RepoSummary> {
    if !params.wants_any(&REPO_BACKED_CHECKS) {
        return Vec::new();
    }
    match list_repos(ctx).await {
        Ok(repos) => {
            if params.wants(DoctorCheck::RepositoriesReady) {
                let (outcome, objects) = repos_ready(&repos);
                out.push(CheckResult::with_denials(
                    DoctorCheck::RepositoriesReady,
                    outcome,
                    objects,
                    Vec::new(),
                ));
            }
            if params.wants(DoctorCheck::CredentialsPresent) {
                out.push(
                    check_credentials(ctx, &repos, params.operator_namespace.as_deref()).await,
                );
            }
            if params.wants(DoctorCheck::SnapshotReplications) {
                out.push(check_snapshot_replications(ctx, Some(&repos), Vec::new()).await);
            }
            repos
        }
        Err(unlistable) => {
            let denials = match &unlistable {
                Outcome::NotPermitted(denials) => denials.clone(),
                Outcome::Pass | Outcome::Warn(_) | Outcome::Fail { .. } => Vec::new(),
            };
            let credentials = credentials_without_repos(&unlistable);
            if params.wants(DoctorCheck::RepositoriesReady) {
                out.push(CheckResult::new(DoctorCheck::RepositoriesReady, unlistable));
            }
            if params.wants(DoctorCheck::CredentialsPresent) {
                out.push(CheckResult::new(
                    DoctorCheck::CredentialsPresent,
                    credentials,
                ));
            }
            // Repos unlistable: the ref-resolution arm is skipped, the
            // suspend/phase/overlap arms still run.
            if params.wants(DoctorCheck::SnapshotReplications) {
                out.push(check_snapshot_replications(ctx, None, denials).await);
            }
            Vec::new()
        }
    }
}

/// **Pure.** The credentials check when the repositories it would read the
/// references from could not be listed: not permitted for the same reason, or
/// skipped.
fn credentials_without_repos(unlistable: &Outcome) -> Outcome {
    match unlistable {
        Outcome::NotPermitted(denials) => Outcome::NotPermitted(denials.clone()),
        Outcome::Pass | Outcome::Warn(_) | Outcome::Fail { .. } => {
            Outcome::Warn("skipped (repositories not listable)".into())
        }
    }
}

/// The three work-scoped checks off one listing pass. A kind that could not be
/// listed degrades ONLY itself: whatever listed is still examined, and the
/// unreadable kind is named next to the verdict.
async fn run_work_checks(
    ctx: &OpsCtx,
    params: &DoctorParams,
    listed_repos: &[RepoSummary],
    now: DateTime<Utc>,
    out: &mut Vec<CheckResult>,
) {
    if !params.wants_any(&WORK_BACKED_CHECKS) {
        return;
    }
    let mut work = list_work(ctx, &work_kinds_for(params)).await;
    if params.wants(DoctorCheck::NoStuckWork) {
        work.repositories = read_holding_repositories(ctx, &work, listed_repos).await;
    }
    out.extend(work_checks(&work, params, now));
}

/// **Pure.** The three work-scoped checks over an already-listed [`Work`], in
/// report order, for the ones `params` asks for.
///
/// Split out of the runner so a caller holding fixture objects gets exactly the
/// rows a live run would produce — the CLI/console parity ratchet feeds both
/// renderers from this (#695).
pub fn work_checks(work: &Work, params: &DoctorParams, now: DateTime<Utc>) -> Vec<CheckResult> {
    let mut out = Vec::new();
    if params.wants(DoctorCheck::NoStuckWork) {
        let (outcome, objects) = stuck(work, params.stuck_threshold, now);
        let degraded = work.degraded_for(DoctorCheck::NoStuckWork);
        let (outcome, denied) = merge_degradation(outcome, &degraded);
        out.push(CheckResult::with_denials(
            DoctorCheck::NoStuckWork,
            outcome,
            objects,
            denied,
        ));
    }
    if params.wants(DoctorCheck::RecentFailures) {
        let (outcome, objects) = recent_failures(work, params.failure_lookback, now);
        let degraded = work.degraded_for(DoctorCheck::RecentFailures);
        let (outcome, denied) = merge_degradation(outcome, &degraded);
        out.push(CheckResult::with_denials(
            DoctorCheck::RecentFailures,
            outcome,
            objects,
            denied,
        ));
    }
    if params.wants(DoctorCheck::RunOutcomes) {
        let (outcome, objects) = run_outcomes(work);
        // Only the kinds this check reads: schedules, policies, maintenances.
        let degraded = work.degraded_for(DoctorCheck::RunOutcomes);
        let (outcome, denied) = merge_degradation(outcome, &degraded);
        out.push(CheckResult::with_denials(
            DoctorCheck::RunOutcomes,
            outcome,
            objects,
            denied,
        ));
    }
    out
}

/// Run the checks this run asked for, in report order, and collect them. Never
/// fails: a check the caller may not run is a `NotPermitted` row and an
/// unreachable one a `Warn`/`Fail` row, rather than aborting the run, so a
/// partial report is still a report.
///
/// With [`DoctorParams::checks`] absent — the CLI's case — this runs all eleven,
/// unchanged. With a subset, the checks outside it produce no row **and do no
/// work**: the shared listings each group depends on are skipped along with the
/// group. See [`DoctorParams::checks`] for why a caller would want that.
pub async fn run_all(ctx: &OpsCtx, params: &DoctorParams, now: DateTime<Utc>) -> DoctorReport {
    let mut checks = Vec::new();
    run_installation_checks(ctx, params, &mut checks).await;
    let repos = run_repo_checks(ctx, params, &mut checks).await;
    run_work_checks(ctx, params, &repos, now, &mut checks).await;
    // The Events list: one of the heaviest reads in a cluster, and the last
    // thing a caller after a specific failure needs.
    if params.wants(DoctorCheck::RecentWarnings) {
        checks.push(check_warnings(ctx, params.event_text, now).await);
    }
    DoctorReport { checks }
}

#[cfg(test)]
mod tests;
