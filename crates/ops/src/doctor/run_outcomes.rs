//! The run-outcomes check (issue #871): did the latest completed run of every
//! run-spawning parent succeed, and did a policy's in-force manual trigger
//! fail?
//!
//! It reads only what the controller recorded — the `LastRunSucceeded`
//! condition on `SnapshotSchedule`, `SnapshotPolicy` and `Maintenance`, and
//! `SnapshotPolicy.status.trigger` — so it agrees with the object's own status
//! and with `kubectl kopiur status`, and a failure the controller has folded
//! survives the failed `Snapshot` being pruned.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{ReadinessMode, effective_policy_readiness};
use kopiur_api::snapshot_policy::TriggerPhase;
use kube::core::ObjectMeta;

use super::{
    FindingKind, FindingSeverity, FindingTarget, ObjectFinding, Outcome, UPGRADE_PLUGIN_FIX, Work,
    join_capped,
};
use crate::run_outcome::{in_force_trigger, last_run_failure};

/// The per-object fix for a failed latest run.
const LAST_RUN_FIX: &str = "find the failed run named in the message (`kubectl describe` the \
                            object, then its failed Snapshot or Job), fix the cause; the next \
                            successful run clears it";

/// The per-object fix for a failed manual trigger.
const TRIGGER_FIX: &str = "fix the cause of the failed Snapshot(s), then set \
                           spec.trigger.manual to a new token to retry; a failed token is \
                           never re-run";

/// The findings and report lines one pass accumulates.
#[derive(Default)]
struct Findings {
    fails: Vec<String>,
    warns: Vec<String>,
    objects: Vec<ObjectFinding>,
}

impl Findings {
    /// Record one finding about `meta`, of `kind`, as `lowercase-kind ns/name:
    /// message` in the report line.
    fn push(
        &mut self,
        kind: FindingKind,
        meta: &ObjectMeta,
        severity: FindingSeverity,
        message: String,
        fix: &str,
    ) {
        let target = FindingTarget::of(kind, meta);
        let line = format!(
            "{} {}/{}: {message}",
            format!("{kind:?}").to_lowercase(),
            target.namespace.as_deref().unwrap_or_default(),
            target.name,
        );
        match severity {
            FindingSeverity::Fail => self.fails.push(line),
            FindingSeverity::Warn => self.warns.push(line),
        }
        let mut finding = target.finding(severity, message);
        finding.fix = Some(fix.to_string());
        self.objects.push(finding);
    }

    /// Flag `LastRunSucceeded=False` on one object.
    fn last_run(&mut self, kind: FindingKind, meta: &ObjectMeta, conditions: &[Condition]) {
        if let Some(problem) = last_run_failure(conditions) {
            self.push(
                kind,
                meta,
                FindingSeverity::Fail,
                format!("last run failed: {problem}"),
                LAST_RUN_FIX,
            );
        }
    }
}

/// Flag a policy's in-force trigger that did not succeed. A trigger the spec
/// no longer carries is history and is never flagged.
///
/// A `Failed` token fails the check under `readiness.mode: RunOutcome`, where
/// it holds the policy `Stalled` until the token changes; under `Reconciled` it
/// gates nothing, so it warns. Exhaustive over [`TriggerPhase`]: a phase this
/// plugin cannot read warns with the upgrade fix rather than reading as
/// healthy.
fn trigger(findings: &mut Findings, policy: &kopiur_api::SnapshotPolicy) {
    let Some(trigger) = in_force_trigger(policy) else {
        return;
    };
    let token = trigger.manual.as_deref().unwrap_or_default();
    let meta = &policy.metadata;
    match trigger.phase.as_ref() {
        Some(TriggerPhase::Failed) => {
            let severity = match effective_policy_readiness(policy.spec.readiness.as_ref()).mode {
                ReadinessMode::RunOutcome => FindingSeverity::Fail,
                ReadinessMode::Reconciled => FindingSeverity::Warn,
            };
            let reason = trigger
                .reason
                .as_deref()
                .filter(|r| !r.is_empty())
                .unwrap_or("(no reason recorded; kubectl describe it)");
            findings.push(
                FindingKind::SnapshotPolicy,
                meta,
                severity,
                format!("manual trigger `{token}` failed: {reason}"),
                TRIGGER_FIX,
            );
        }
        Some(TriggerPhase::Unknown(raw)) => findings.push(
            FindingKind::SnapshotPolicy,
            meta,
            FindingSeverity::Warn,
            format!(
                "manual trigger `{token}` is in phase `{raw}`, which this plugin cannot read; \
                 upgrade it to the operator's version"
            ),
            UPGRADE_PLUGIN_FIX,
        ),
        Some(TriggerPhase::Pending | TriggerPhase::Running | TriggerPhase::Succeeded) | None => {}
    }
}

/// **Pure.** The run-outcomes verdict over an already-listed [`Work`], with one
/// [`ObjectFinding`] per object it names.
///
/// - `LastRunSucceeded=False` on a `SnapshotSchedule`, `SnapshotPolicy` or
///   `Maintenance` → Fail: the newest completed run did not succeed, whatever
///   `readiness.mode` says. `Unknown` (no run yet) and an absent condition (an
///   operator older than #871) are quiet.
/// - a policy's in-force manual trigger `Failed` → Fail under `RunOutcome`,
///   Warn under `Reconciled` (see [`trigger`]).
pub fn run_outcomes(work: &Work) -> (Outcome, Vec<ObjectFinding>) {
    let mut findings = Findings::default();
    for s in &work.schedules {
        let conditions = s.status.as_ref().map(|st| st.conditions.as_slice());
        findings.last_run(
            FindingKind::SnapshotSchedule,
            &s.metadata,
            conditions.unwrap_or_default(),
        );
    }
    for p in &work.policies {
        let conditions = p.status.as_ref().map(|st| st.conditions.as_slice());
        findings.last_run(
            FindingKind::SnapshotPolicy,
            &p.metadata,
            conditions.unwrap_or_default(),
        );
        trigger(&mut findings, p);
    }
    for m in &work.maintenances {
        let conditions = m.status.as_ref().map(|st| st.conditions.as_slice());
        findings.last_run(
            FindingKind::Maintenance,
            &m.metadata,
            conditions.unwrap_or_default(),
        );
    }
    let Findings {
        mut fails,
        warns,
        objects,
    } = findings;
    if !fails.is_empty() {
        fails.extend(warns);
        let outcome = Outcome::Fail {
            what: format!("latest runs failed: {}", join_capped(&fails, 5)),
            why: "the newest backup or maintenance run did not succeed, so the data it protects \
                  is going stale; under readiness.mode: RunOutcome the object is also not Ready, \
                  holding any GitOps health check that waits on it"
                .into(),
            fix: "`kubectl describe` each named object for the failed Snapshot or Job, fix the \
                  cause, and let the next run (or a new spec.trigger.manual token) succeed"
                .into(),
        };
        return (outcome, objects);
    }
    if warns.is_empty() {
        (Outcome::Pass, objects)
    } else {
        (Outcome::Warn(join_capped(&warns, 5)), objects)
    }
}
