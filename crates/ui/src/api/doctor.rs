//! `GET /api/v1/doctor` — the same checks `kubectl kopiur doctor` runs, served
//! out of `kopiur_ops::doctor` so the CLI and the UI can never disagree about
//! whether a cluster is healthy.
//!
//! # It runs as the caller, and it never fails
//!
//! Every check goes through the caller's impersonated client, so a namespace-
//! scoped user gets the report their own permissions can support — `run_all`
//! reports a check they may not run as `NotPermitted`, naming each refused
//! request, rather than aborting. The endpoint therefore always answers 200
//! with a report; a red check is data, not an error.
//!
//! # A caller can ask for less
//!
//! The full run is expensive — a `dryRun` create through the admission chain, a
//! Secret read per credential reference across the fleet, and a cluster-wide
//! Events list — which is too much for a dashboard that re-fetches whenever a
//! tab regains focus. `?checks=` names the subset to run, and the work behind
//! the checks left out is not done at all. The report then carries only the
//! rows that ran, so a consumer must count outcomes from `checks` rather than
//! assuming ten.

use axum::extract::State;
use axum::{Json, Router, routing::get};
use chrono::Utc;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::time::Duration;

use kopiur_ops::OpsCtx;
use kopiur_ops::doctor::{
    CheckResult, Denial, DoctorCheck, DoctorParams, DoctorReport, FindingKind, FindingSeverity,
    ObjectFinding, OtherObjectFinding, Outcome, Severity, doctor_scope, run_all,
};
use kopiur_ui_model::views::{
    DoctorCheckView, DoctorDenialView, DoctorObjectView, DoctorOtherObjectView, DoctorOutcomeView,
    DoctorReportView, DoctorScopeView, ObjectKind,
};

use crate::AppState;
use crate::api::problem::{ApiError, problem};
use crate::api::{UiQuery, client_for, ops_ctx};
use crate::auth::CurrentIdentity;
use crate::auth::redact::redact_text;
use crate::config::UiConfig;

/// How long a `Snapshot`/`Restore` may sit non-terminal before doctor calls it
/// stuck, when the caller does not say. Matches the CLI's own default.
const DEFAULT_STUCK_THRESHOLD: Duration = Duration::from_secs(60 * 60);
/// How far back a terminal failure counts as a current problem, by default.
const DEFAULT_FAILURE_LOOKBACK: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest window either knob may name — a year, past which the check is
/// asking about history rather than health.
const MAX_WINDOW_SECONDS: u64 = 365 * 24 * 60 * 60;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new().route("/doctor", get(handler))
}

/// The two windows doctor's verdicts depend on, and the namespace to scope them
/// to.
///
/// `deny_unknown_fields`: this query had no `namespace` and no denial, so
/// `?namespace=media` was accepted and ignored — a selector that silently does
/// nothing shows a green cluster while the namespace the user was actually
/// asking about burns. Now it either scopes the run or is a 400.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DoctorQuery {
    /// Seconds a `Snapshot`/`Restore` may be non-terminal before it is stuck.
    #[serde(default)]
    pub stuck_threshold: Option<u64>,
    /// Seconds back a terminal failure still counts as current.
    #[serde(default)]
    pub failure_lookback: Option<u64>,
    /// Restrict the checks that *can* be restricted to this namespace; absent
    /// runs cluster-wide. See [`doctor_ctx`] for which checks it moves and which
    /// stay installation-wide whatever this says.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Run only these checks, as a comma-separated list of the ids
    /// [`check_id`] produces (`repositories-ready,no-stuck-work`). Absent runs
    /// all eleven, exactly as before this parameter existed.
    ///
    /// Comma-separated rather than repeated (`?checks=a&checks=b`) because
    /// `axum`'s `Query` deserializes with `serde_urlencoded`, which has no
    /// sequence support: a repeated key would silently keep only one value,
    /// which is precisely the shape of failure `deny_unknown_fields` was added
    /// to this query to prevent. [`parse_checks`] rejects an unrecognized id
    /// with a 400 naming every valid one.
    ///
    /// A caller that asks for a subset gets a **shorter report**, not a report
    /// with the rest passing — an absent row means "not run".
    #[serde(default)]
    pub checks: Option<String>,
}

/// The context one doctor run reads through.
///
/// `?namespace=` narrows the run's **scope**, not its context namespace, and
/// those are two different things here. Which checks it moves is published per
/// row as `DoctorCheckView.scope` — see [`check_scope`], which is the contract;
/// this comment is only orientation, and the prose that used to live here in
/// its place was wrong about two of the ten (it called the repository checks
/// namespace-scoped, and `list_repos` lists `ClusterRepository` cluster-wide).
///
/// Roughly: the work-backed checks and the events check narrow completely, the
/// three repository-backed ones narrow for `Repository` and not for
/// `ClusterRepository`, and the four installation checks do not narrow at all.
///
/// `webhook-admits` is why this is not simply `ops_ctx(cfg, client, namespace)`:
/// it dry-run-applies a `SnapshotPolicy` into `ctx.namespace` to see whether the
/// admission webhook answers. Moving that into the caller's namespace would make
/// a user without `create` there see "the webhook is not admitting" — a red
/// check about the installation, caused by their own RBAC. So the scope moves
/// and the namespace does not.
fn doctor_ctx(cfg: &UiConfig, client: kube::Client, namespace: Option<&str>) -> OpsCtx {
    scoped_for(ops_ctx(cfg, client, None), namespace)
}

/// **Pure.** Narrow a cluster-wide context to one namespace's *scope*, leaving
/// its `namespace` — the operator's — alone. See [`doctor_ctx`].
pub fn scoped_for(mut ctx: OpsCtx, namespace: Option<&str>) -> OpsCtx {
    // The same decision the CLI makes (`kopiur_ops::doctor::doctor_scope`), so
    // the two surfaces read the same objects for the same request (#695).
    ctx.scope = doctor_scope(namespace);
    ctx
}

/// **Pure.** The stable identifier for one check: [`DoctorCheck::id`], the one
/// derivation every surface shares.
pub fn check_id(check: DoctorCheck) -> String {
    check.id()
}

/// **Pure.** Every check id this endpoint accepts, comma-separated, for a
/// refusal. Derived from [`DoctorCheck::ALL`] through the same [`check_id`] the
/// report uses, so an id the parser accepts cannot be missing from the error
/// that lists them — and a check added later joins both at once.
fn accepted_check_ids() -> String {
    DoctorCheck::ALL
        .iter()
        .map(|c| check_id(*c))
        .collect::<Vec<_>>()
        .join(", ")
}

/// **Pure.** Parse the `checks` selector. `None` in, `None` out — an absent
/// selector runs everything.
///
/// Every failure names the whole accepted vocabulary rather than only the
/// offending token: a caller who mistyped one id usually cannot see the list
/// anywhere else, and this query is `deny_unknown_fields` precisely so that a
/// selector which does not do what it says is a 400 rather than a quietly
/// broader report than the caller asked for.
fn parse_checks(raw: Option<&str>) -> Result<Option<BTreeSet<DoctorCheck>>, ApiError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut selected = BTreeSet::new();
    for token in raw.split(',') {
        let id = token.trim();
        if id.is_empty() {
            continue;
        }
        let found = DoctorCheck::ALL.iter().find(|c| check_id(**c) == id);
        match found {
            Some(check) => {
                selected.insert(*check);
            }
            None => {
                return Err(problem(
                    400,
                    "invalid-filter",
                    format!("`{id}` is not a doctor check."),
                    "An unknown id would silently drop a check, which reads as a pass.",
                    format!(
                        "use a comma-separated subset of: {}; or drop `checks` to run them all",
                        accepted_check_ids()
                    ),
                ));
            }
        }
    }
    if selected.is_empty() {
        return Err(problem(
            400,
            "invalid-filter",
            "`checks` names no check.".to_string(),
            "An empty report would look like a healthy cluster.",
            format!(
                "name at least one of: {}; or drop `checks` to run them all",
                accepted_check_ids()
            ),
        ));
    }
    Ok(Some(selected))
}

/// **Pure.** How much of the cluster one check actually reads.
///
/// Exhaustive over [`DoctorCheck`], so a check added later cannot ship without
/// stating its scope. Each arm is derived from the *reads the check performs*,
/// not from its title — which is the whole point. The client used to keep its
/// own two-way table beside a prose contract in this module's docs, and the
/// prose was a simplification: [`kopiur_ops::doctor::list_repos`] lists
/// `Repository` inside `?namespace=` but `ClusterRepository` cluster-wide, so
/// the UI printed "scoped to media" over two checks that also answer for every
/// other namespace. Those two are [`DoctorScopeView::Mixed`].
///
/// The three installation-wide checks read cluster-scoped objects (CRDs) or the
/// operator's own Deployments, found by chart labels across every namespace when
/// the server does not know where the operator runs; `webhook-admits` dry-runs
/// into the operator's namespace, never the caller's (see [`doctor_ctx`]). None
/// of the four moves when `?namespace=` does.
pub fn check_scope(check: DoctorCheck) -> DoctorScopeView {
    match check {
        // Reads `CustomResourceDefinition`, a cluster-scoped kind.
        DoctorCheck::CrdsInstalled => DoctorScopeView::Installation,
        // Reads the operator's own Deployment by chart labels — in
        // `operator_namespace` when the server knows it, across all namespaces
        // otherwise. Either way not the caller's namespace.
        DoctorCheck::ControllerRunning | DoctorCheck::WebhookRunning => {
            DoctorScopeView::Installation
        }
        // Dry-run-creates a SnapshotPolicy in the OPERATOR's namespace, so the
        // verdict is about the installation's webhook, never about the caller's
        // namespace or their `create` rights in it.
        DoctorCheck::WebhookAdmits => DoctorScopeView::Installation,
        // Both read `list_repos`: `Repository` narrowed by the scope, and
        // `ClusterRepository` always cluster-wide. `credentials-present` then
        // reads namespaced Secrets for whatever that returned — including the
        // Secrets a ClusterRepository pins in namespaces the caller did not ask
        // about.
        DoctorCheck::RepositoriesReady | DoctorCheck::CredentialsPresent => DoctorScopeView::Mixed,
        // Lists namespaced `SnapshotReplication`s, but resolves each one's
        // repository refs against `list_repos` — so a ref to a
        // `ClusterRepository` is judged on a cluster-scoped object.
        DoctorCheck::SnapshotReplications => DoctorScopeView::Mixed,
        // Both read `list_work`: Snapshot, Restore, SnapshotSchedule and
        // SnapshotPolicy, every one of them namespaced. The stuck check also
        // looks up the repository holding a Snapshot or Restore, possibly a
        // `ClusterRepository`, but only ever reports on the held object.
        DoctorCheck::NoStuckWork | DoctorCheck::RecentFailures => DoctorScopeView::Namespace,
        // Reads `list_work`'s SnapshotSchedule and SnapshotPolicy listings
        // plus its own `Maintenance` listing, all namespaced.
        DoctorCheck::RunOutcomes => DoctorScopeView::Namespace,
        // Lists `Event`s, a namespaced kind.
        DoctorCheck::RecentWarnings => DoctorScopeView::Namespace,
    }
}

/// **Pure.** The wire outcome for a severity. Exhaustive over the shared
/// [`Severity`] the CLI's `ok`/`skip`/`warn`/`FAIL` column also reads, so the
/// console's lamp and the CLI cannot diverge (#695).
pub fn view_outcome(severity: Severity) -> DoctorOutcomeView {
    match severity {
        Severity::Pass => DoctorOutcomeView::Pass,
        Severity::NotPermitted => DoctorOutcomeView::NotPermitted,
        Severity::Warn => DoctorOutcomeView::Warn,
        Severity::Fail => DoctorOutcomeView::Fail,
    }
}

/// **Pure.** One refused request onto the wire, with the sentence and fix
/// [`Denial`] writes — the words the CLI prints, so the SPA composes none.
pub fn view_denial(denial: &Denial) -> DoctorDenialView {
    DoctorDenialView {
        verb: denial.verb.to_string(),
        resource: denial.resource.clone(),
        namespace: denial.namespace.clone(),
        sentence: denial.sentence(),
        fix: denial.fix(),
    }
}

/// **Pure.** Project one check's result onto the wire view.
///
/// Exhaustive over [`Outcome`]. Only a `Fail` carries what/why/fix: a `Warn`'s
/// single sentence is its whole story and splitting it into three would put
/// words in the check's mouth, and a `Pass` has nothing to say. A
/// `NotPermitted` says everything in `denied`, so it sets none of the three:
/// there is no sentence here for a client to search.
pub fn view_check(result: &CheckResult) -> DoctorCheckView {
    let (what, why, fix) = match &result.outcome {
        Outcome::Pass | Outcome::NotPermitted(_) => (None, None, None),
        Outcome::Warn(message) => (Some(message.clone()), None, None),
        Outcome::Fail { what, why, fix } => {
            (Some(what.clone()), Some(why.clone()), Some(fix.clone()))
        }
    };
    DoctorCheckView {
        check: check_id(result.check),
        title: result.check.title().to_string(),
        outcome: view_outcome(result.outcome.severity()),
        scope: check_scope(result.check),
        what,
        why,
        fix,
        objects: result.objects.iter().map(view_object).collect(),
        other_objects: result.other_objects.iter().map(view_other_object).collect(),
        denied: result.denied.iter().map(view_denial).collect(),
        note: result.note.clone(),
    }
}

/// **Pure.** One object finding onto the wire. Exhaustive over both enums, so
/// a kind or severity added to doctor cannot reach the console unmapped.
pub fn view_object(finding: &ObjectFinding) -> DoctorObjectView {
    let kind = match finding.kind {
        FindingKind::Repository => ObjectKind::Repository,
        FindingKind::ClusterRepository => ObjectKind::ClusterRepository,
        FindingKind::SnapshotPolicy => ObjectKind::SnapshotPolicy,
        FindingKind::SnapshotSchedule => ObjectKind::SnapshotSchedule,
        FindingKind::Snapshot => ObjectKind::Snapshot,
        FindingKind::Restore => ObjectKind::Restore,
        FindingKind::RepositoryReplication => ObjectKind::RepositoryReplication,
        FindingKind::SnapshotReplication => ObjectKind::SnapshotReplication,
        FindingKind::Maintenance => ObjectKind::Maintenance,
    };
    DoctorObjectView {
        kind,
        namespace: finding.namespace.clone(),
        name: finding.name.clone(),
        failing: failing(finding.severity),
        message: finding.message.clone(),
        fix: finding.fix.clone(),
        at: finding.at.map(|t| t.to_rfc3339()),
    }
}

/// **Pure.** Whether a finding is part of why its check failed. Exhaustive.
fn failing(severity: FindingSeverity) -> bool {
    match severity {
        FindingSeverity::Fail => true,
        FindingSeverity::Warn => false,
    }
}

/// **Pure.** A finding on a kind this build does not know, onto the wire.
///
/// Its message is the same text an [`ObjectFinding`]'s is — for the only check
/// that produces one today, an Event's note, already through
/// [`DoctorParams::event_text`] (`redact_text`) when it was collected — so it
/// is masked exactly as the findings beside it are.
pub fn view_other_object(finding: &OtherObjectFinding) -> DoctorOtherObjectView {
    DoctorOtherObjectView {
        kind: finding.kind.clone(),
        namespace: finding.namespace.clone(),
        name: finding.name.clone(),
        failing: failing(finding.severity),
        message: finding.message.clone(),
        at: finding.at.map(|t| t.to_rfc3339()),
    }
}

/// **Pure.** The whole report.
pub fn view_report(report: &DoctorReport, ran_at: &str) -> DoctorReportView {
    DoctorReportView {
        checks: report.checks.iter().map(view_check).collect(),
        exit_code: report.exit_code(),
        ran_at: ran_at.to_string(),
    }
}

/// **Pure.** Validate a window the caller named.
fn window(value: Option<u64>, default: Duration, field: &str) -> Result<Duration, ApiError> {
    match value {
        None => Ok(default),
        Some(0) => Err(problem(
            400,
            "invalid-filter",
            format!("`{field}` must be a positive number of seconds."),
            "Zero would report every piece of work as stuck.",
            format!("drop {field} to use the default, or give it a positive value"),
        )),
        Some(seconds) if seconds > MAX_WINDOW_SECONDS => Err(problem(
            400,
            "invalid-filter",
            format!("`{field}` is longer than a year."),
            "The doctor checks current health, not history.",
            format!("use a {field} of at most {MAX_WINDOW_SECONDS} seconds"),
        )),
        Some(seconds) => Ok(Duration::from_secs(seconds)),
    }
}

/// **Pure.** The run a query asks for.
fn doctor_params(
    operator_namespace: Option<String>,
    q: &DoctorQuery,
) -> Result<DoctorParams, ApiError> {
    Ok(DoctorParams {
        stuck_threshold: window(q.stuck_threshold, DEFAULT_STUCK_THRESHOLD, "stuckThreshold")?,
        failure_lookback: window(
            q.failure_lookback,
            DEFAULT_FAILURE_LOOKBACK,
            "failureLookback",
        )?,
        // An in-cluster server knows where the operator runs, which saves doctor
        // the label-driven search across every namespace the CLI has to do.
        operator_namespace,
        checks: parse_checks(q.checks.as_deref())?,
        // The same event notes `/events` shows, masked the same way.
        event_text: redact_text,
    })
}

/// `GET /api/v1/doctor?stuckThreshold=&failureLookback=&namespace=&checks=`
async fn handler(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<DoctorQuery>,
) -> Result<Json<DoctorReportView>, ApiError> {
    let params = doctor_params(app.cfg.operator_namespace.clone(), &q)?;

    let client = client_for(&app, &id)?;
    // Cluster-wide unless the caller narrowed it: doctor's question is about the
    // whole installation, and a caller who may not see part of it gets that
    // check reported as not permitted rather than an error.
    let ctx = doctor_ctx(&app.cfg, client, q.namespace.as_deref());
    let now = Utc::now();
    let report = run_all(&ctx, &params, now).await;
    Ok(Json(view_report(&report, &now.to_rfc3339())))
}

#[cfg(test)]
mod tests;
