//! Per-object findings ([`ObjectFinding`]) and the assembled [`DoctorReport`].

use chrono::{DateTime, Utc};
use kopiur_api::common::RepositoryKind;
use kopiur_api::gates::GateSeverity;
use serde::Serialize;

use super::{CheckResult, Outcome, Severity};

/// The kind of object a finding is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FindingKind {
    /// `Repository`.
    Repository,
    /// `ClusterRepository`.
    ClusterRepository,
    /// `SnapshotPolicy`.
    SnapshotPolicy,
    /// `SnapshotSchedule`.
    SnapshotSchedule,
    /// `Snapshot`.
    Snapshot,
    /// `Restore`.
    Restore,
    /// `SnapshotReplication`.
    SnapshotReplication,
    /// `Maintenance`.
    Maintenance,
}

impl From<RepositoryKind> for FindingKind {
    fn from(kind: RepositoryKind) -> Self {
        match kind {
            RepositoryKind::Repository => Self::Repository,
            RepositoryKind::ClusterRepository => Self::ClusterRepository,
        }
    }
}

/// How loudly one object's finding counts: the same two levels a check has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FindingSeverity {
    /// It is why the check failed.
    Fail,
    /// Reported, never counted as red.
    Warn,
}

impl From<GateSeverity> for FindingSeverity {
    fn from(severity: GateSeverity) -> Self {
        match severity {
            GateSeverity::Fail => Self::Fail,
            GateSeverity::Warn => Self::Warn,
        }
    }
}

/// One object a check found something wrong with.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectFinding {
    /// Its kind.
    pub kind: FindingKind,
    /// Its namespace; `None` for a cluster-scoped object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// Whether this object is part of why the check failed.
    pub severity: FindingSeverity,
    /// What is wrong with it — the same words the outcome uses, without the
    /// object's name in front.
    pub message: String,
    /// What to do, when the check knows something more specific than the
    /// operator's own message says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    /// When it went wrong, when the check can date it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
}

/// Which object a finding names: kind, namespace, name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FindingTarget {
    pub(super) kind: FindingKind,
    pub(super) namespace: Option<String>,
    pub(super) name: String,
}

impl FindingTarget {
    pub(super) fn of(kind: FindingKind, meta: &kube::core::ObjectMeta) -> Self {
        Self {
            kind,
            namespace: meta.namespace.clone(),
            name: meta.name.clone().unwrap_or_default(),
        }
    }

    pub(super) fn finding(&self, severity: FindingSeverity, message: String) -> ObjectFinding {
        ObjectFinding {
            kind: self.kind,
            namespace: self.namespace.clone(),
            name: self.name.clone(),
            severity,
            message,
            fix: None,
            at: None,
        }
    }
}

/// The full report (`-o json|yaml` emits this).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorReport {
    /// All check results, in run order.
    pub checks: Vec<CheckResult>,
}

impl DoctorReport {
    /// Exit code: 1 iff any check failed. A warning does not fail the run, and
    /// neither does a check the caller was not permitted to run.
    pub fn exit_code(&self) -> u8 {
        let failed = self
            .checks
            .iter()
            .any(|c| matches!(c.outcome, Outcome::Fail { .. }));
        u8::from(failed)
    }

    /// **Pure.** `(id, severity)` per row, in run order — the projection every
    /// surface must agree on. The CLI/console parity ratchet compares each
    /// renderer's output against this.
    pub fn verdicts(&self) -> Vec<(String, Severity)> {
        self.checks
            .iter()
            .map(|c| (c.check.id(), c.outcome.severity()))
            .collect()
    }
}
