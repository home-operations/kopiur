//! Recent failures: the terminally-`Failed` `Snapshot`/`Restore` window and
//! its findings.

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::gates::{GateScope, GateSeverity};
use kopiur_api::{RestorePhase, SnapshotPhase};

use super::{
    FindingKind, FindingSeverity, FindingTarget, GateHit, ObjectFinding, Outcome, Work,
    conditions_of, describe_gate, first_gate, join_capped, object_label,
};
use crate::conditions::failing_since;

/// One terminally-`Failed` object.
pub(super) struct FailureEntry {
    /// `snapshot media/nightly-1`.
    object: String,
    target: FindingTarget,
    /// When the failure was recorded; `None` when nothing dates it (treated as
    /// old, so an undatable failure can never flip doctor red forever).
    at: Option<DateTime<Utc>>,
    /// The operator's diagnosis: the registered gate that explains the failure
    /// when there is one, else the kstatus condition message.
    message: Option<String>,
    /// Set when a `Warn`-severity registry row explains this failure.
    ///
    /// The registry's severity is authoritative on BOTH paths, not just the
    /// in-flight one. `RepositoryWritable=False` is the case that matters: its
    /// writer sets `phase: Failed` in the same status patch, so a repository
    /// deliberately flipped to `mode: ReadOnly` for a migration produces one
    /// fresh `Failed` Snapshot per schedule slot. Windowing those as current
    /// problems would exit 1 for as long as the migration lasts — exactly the
    /// "a green/red verdict must not hinge on it" the row's own comment
    /// forbids. Explained failures are reported, never counted as red.
    explained_by_warn_gate: bool,
    /// The failed object still owns a kopia snapshot: the run failed AFTER the
    /// snapshot was written (an `afterSnapshot` hook, for example), so it is a
    /// real restore point. No history bound ever deletes one, and doctor must
    /// never advise deleting one blindly: under the default
    /// `deletionPolicy: Delete`, deleting the CR deletes the backup with it.
    owns_backup: bool,
}

/// The patch that drops a failed Snapshot's CR but keeps the kopia snapshot it
/// owns: `Retain` releases the finalizer without `kopia snapshot delete`.
pub(super) fn keep_backup_fix(target: &FindingTarget) -> String {
    format!(
        "this failed run still owns a kopia snapshot, so deleting it under the default \
         `deletionPolicy: Delete` deletes that backup too. To keep the backup and drop only the \
         row: `kubectl patch snapshot -n {ns} {name} --type merge -p \
         '{{\"spec\":{{\"deletionPolicy\":\"Retain\"}}}}'`, then delete it",
        ns = target.namespace.as_deref().unwrap_or_default(),
        name = target.name,
    )
}

/// When a terminal object recorded its failure: [`failing_since`] — the newest
/// transition among the kstatus failure markers — falling back to
/// `creationTimestamp`. There is no `completionTime` on these kinds.
pub(super) fn failed_at(
    conditions: &[Condition],
    meta: &kube::core::ObjectMeta,
) -> Option<DateTime<Utc>> {
    failing_since(conditions).or_else(|| {
        meta.creation_timestamp
            .as_ref()
            .and_then(|t| DateTime::from_timestamp(t.0.as_second(), 0))
    })
}

/// The operator's failure diagnosis: the `Ready` condition message (which every
/// terminal write stamps), else the `Stalled` one.
pub(super) fn failure_message(conditions: &[Condition]) -> Option<String> {
    let pick = |type_: &str| {
        conditions
            .iter()
            .find(|c| c.type_ == type_)
            .map(|c| c.message.clone())
            .filter(|m| !m.is_empty())
    };
    pick(kopiur_api::consts::READY_CONDITION)
        .or_else(|| pick(kopiur_api::consts::STALLED_CONDITION))
}

/// Terminal failures split by the `--failure-lookback` window. Pure.
///
/// The window exists because `failedJobsHistoryLimit` KEEPS Failed CRs by
/// design: an unbounded "any Failed object fails doctor" contract would leave
/// a healthy install permanently red because one backup failed last month.
/// Recent = a current problem (Fail); older = retained history (Warn).
pub(super) fn failures_outcome(
    entries: &[FailureEntry],
    now: DateTime<Utc>,
    lookback: std::time::Duration,
) -> Outcome {
    let lookback_label = kopiur_api::render_go_duration(lookback);
    let window =
        chrono::Duration::from_std(lookback).unwrap_or_else(|_| chrono::Duration::hours(24));
    let cutoff = now - window;
    // A failure a Warn-severity gate explains never enters the window at all.
    let (explained, unexplained): (Vec<&FailureEntry>, Vec<&FailureEntry>) =
        entries.iter().partition(|e| e.explained_by_warn_gate);
    let (recent, older): (Vec<&&FailureEntry>, Vec<&&FailureEntry>) = unexplained
        .iter()
        .partition(|e| e.at.is_some_and(|t| t > cutoff));
    let line = |e: &FailureEntry| {
        format!(
            "{}{}{}",
            e.object,
            e.at.map(|t| format!(" at {}", t.to_rfc3339()))
                .unwrap_or_default(),
            e.message
                .as_deref()
                .map(|m| format!(": {m}"))
                .unwrap_or_default()
        )
    };
    let explained_lines: Vec<String> = explained.iter().map(|e| line(e)).collect();
    if !recent.is_empty() {
        let mut lines: Vec<String> = recent.iter().map(|e| line(e)).collect();
        let older_note = if older.is_empty() {
            String::new()
        } else {
            format!(
                " (plus {} older failure(s) retained as history)",
                older.len()
            )
        };
        let recent_count = recent.len();
        // Explained failures are listed alongside, never counted as red.
        lines.extend(explained_lines);
        return Outcome::Fail {
            what: format!(
                "{recent_count} failed in the last {lookback_label}: {}{older_note}",
                join_capped(&lines, 10)
            ),
            why: "a Failed Snapshot/Restore means the backup or restore did not happen".into(),
            fix: "check `kubectl kopiur logs snapshot|restore <name>` and `kubectl describe`; \
                  change the window with --failure-lookback"
                .into(),
        };
    }
    if older.is_empty() && explained_lines.is_empty() {
        return Outcome::Pass;
    }
    let mut note = Vec::new();
    if !explained_lines.is_empty() {
        note.push(format!(
            "{} failure(s) explained by a deliberate configuration: {}",
            explained_lines.len(),
            join_capped(&explained_lines, 5)
        ));
    }
    if !older.is_empty() {
        note.push(retained_history_note(&older, &lookback_label));
    }
    Outcome::Warn(note.join("; "))
}

/// The sentence for failures older than the window: what is there, why it is
/// still there, and how it goes away. **Pure.**
///
/// Deliberately a SUMMARY, not a list (issue #695): retained history is a
/// steady state — up to `failedJobsHistoryLimit` rows per schedule and
/// repository, kept on purpose — so naming every row turned a calm Warn into a
/// wall of text that read like an outage. The per-object list still travels in
/// the check's `objects` (`-o json`, the console's findings); this sentence
/// answers "where do these come from, and when are they purged".
pub(super) fn retained_history_note(older: &[&&FailureEntry], lookback_label: &str) -> String {
    let mut per_ns: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for e in older {
        *per_ns
            .entry(e.target.namespace.as_deref().unwrap_or("(cluster)"))
            .or_default() += 1;
    }
    let by_ns: Vec<String> = per_ns.iter().map(|(ns, n)| format!("{ns} {n}")).collect();
    let oldest = older
        .iter()
        .filter_map(|e| e.at)
        .min()
        .map(|t| format!(", oldest {}", t.to_rfc3339()))
        .unwrap_or_default();
    // Never advise deleting a restore point blindly (Greptile on #703).
    let owning = older.iter().filter(|e| e.owns_backup).count();
    let keep_backups = if owning == 0 {
        String::new()
    } else {
        format!(
            " {owning} of them still own a kopia snapshot (the run failed after the snapshot \
             was written) and are never pruned automatically; deleting one under the default \
             `deletionPolicy: Delete` also deletes that backup, so set its \
             `spec.deletionPolicy: Retain` first to keep the backup and drop only the row (each \
             one's finding in `-o json` carries the exact command)."
        )
    };
    format!(
        "{count} failed object(s) retained as history, none in the last {lookback_label} \
         (by namespace: {by_ns}{oldest}). They are kept on purpose so a past failure can \
         still be diagnosed: each SnapshotSchedule keeps its newest `failedJobsHistoryLimit` \
         (default {limit}) failed Snapshots per repository and deletes older ones as newer \
         failures arrive, failed manual Snapshots keep the newest {limit} per SnapshotPolicy, \
         and Restores are never pruned — so a burst of failures stays until newer failures \
         displace it.{keep_backups} To clear the rest, delete the ones you have diagnosed \
         (`kubectl delete snapshot -n <namespace> <name>`) or lower failedJobsHistoryLimit; \
         `-o json` names every object",
        count = older.len(),
        by_ns = join_capped(&by_ns, 8),
        limit = kopiur_api::consts::DEFAULT_FAILED_JOBS_HISTORY_LIMIT,
    )
}

/// Build one [`FailureEntry`], letting a `Warn`-severity registry row explain
/// (and de-escalate) the failure. Pure.
pub(super) fn failure_entry(
    object: String,
    target: FindingTarget,
    conditions: &[Condition],
    meta: &kube::core::ObjectMeta,
    covers: fn(GateScope) -> bool,
) -> FailureEntry {
    let warn_gate = match first_gate(conditions, covers) {
        Some(GateHit::Known(gate, cond)) if gate.severity == GateSeverity::Warn => {
            Some(describe_gate(gate, cond))
        }
        // A Fail-severity gate adds nothing here: the object is already red and
        // the window is the right instrument for it.
        Some(GateHit::Known(..) | GateHit::Unregistered(..)) | None => None,
    };
    FailureEntry {
        object,
        target,
        at: failed_at(conditions, meta),
        explained_by_warn_gate: warn_gate.is_some(),
        message: warn_gate.or_else(|| failure_message(conditions)),
        owns_backup: false,
    }
}

/// Terminally-`Failed` Snapshots/Restores, windowed by `--failure-lookback`.
#[cfg(test)]
pub(super) fn check_recent_failures(
    work: &Work,
    lookback: std::time::Duration,
    now: DateTime<Utc>,
) -> Outcome {
    recent_failures(work, lookback, now).0
}

/// [`check_recent_failures`], with one [`ObjectFinding`] per failed object.
/// Pure.
pub(super) fn recent_failures(
    work: &Work,
    lookback: std::time::Duration,
    now: DateTime<Utc>,
) -> (Outcome, Vec<ObjectFinding>) {
    let mut entries = Vec::new();
    for s in &work.snapshots {
        if s.status.as_ref().and_then(|st| st.phase.as_ref()) == Some(&SnapshotPhase::Failed) {
            let mut entry = failure_entry(
                object_label("snapshot", &s.metadata),
                FindingTarget::of(FindingKind::Snapshot, &s.metadata),
                conditions_of(s.status.as_ref().map(|st| &st.conditions)),
                &s.metadata,
                GateScope::covers_snapshot,
            );
            entry.owns_backup = s.status.as_ref().is_some_and(|st| st.snapshot.is_some());
            entries.push(entry);
        }
    }
    for r in &work.restores {
        if r.status.as_ref().and_then(|st| st.phase.as_ref()) == Some(&RestorePhase::Failed) {
            entries.push(failure_entry(
                object_label("restore", &r.metadata),
                FindingTarget::of(FindingKind::Restore, &r.metadata),
                conditions_of(r.status.as_ref().map(|st| &st.conditions)),
                &r.metadata,
                GateScope::covers_restore,
            ));
        }
    }
    let outcome = failures_outcome(&entries, now, lookback);
    (outcome, failure_findings(&entries, now, lookback))
}

/// One [`ObjectFinding`] per failed object: a failure inside the window that
/// no deliberate configuration explains is part of the check's Fail; the rest
/// are history. Pure — the same partition [`failures_outcome`] makes.
pub(super) fn failure_findings(
    entries: &[FailureEntry],
    now: DateTime<Utc>,
    lookback: std::time::Duration,
) -> Vec<ObjectFinding> {
    let window =
        chrono::Duration::from_std(lookback).unwrap_or_else(|_| chrono::Duration::hours(24));
    let cutoff = now - window;
    entries
        .iter()
        .map(|e| {
            let recent = !e.explained_by_warn_gate && e.at.is_some_and(|t| t > cutoff);
            let severity = if recent {
                FindingSeverity::Fail
            } else {
                FindingSeverity::Warn
            };
            let mut finding = e.target.finding(
                severity,
                e.message
                    .clone()
                    .unwrap_or_else(|| "failed; the operator left no message".to_string()),
            );
            finding.at = e.at;
            if e.owns_backup {
                finding.fix = Some(keep_backup_fix(&e.target));
            }
            finding
        })
        .collect()
}
