//! Per-object findings ([`ObjectFinding`]) and the assembled [`DoctorReport`].

use chrono::{DateTime, Utc};
use kopiur_api::common::RepositoryKind;
use kopiur_api::gates::GateSeverity;
use serde::Serialize;

use super::{CheckResult, Outcome, Severity};

/// The kind of object a finding is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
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
    /// `RepositoryReplication`.
    RepositoryReplication,
    /// `SnapshotReplication`.
    SnapshotReplication,
    /// `Maintenance`.
    Maintenance,
}

impl FindingKind {
    /// Every kind a finding can be about.
    pub const ALL: [Self; 9] = [
        Self::Repository,
        Self::ClusterRepository,
        Self::SnapshotPolicy,
        Self::SnapshotSchedule,
        Self::Snapshot,
        Self::Restore,
        Self::RepositoryReplication,
        Self::SnapshotReplication,
        Self::Maintenance,
    ];

    /// **Pure.** The Kubernetes `kind`.
    pub fn kind_str(self) -> &'static str {
        match self {
            Self::Repository => "Repository",
            Self::ClusterRepository => "ClusterRepository",
            Self::SnapshotPolicy => "SnapshotPolicy",
            Self::SnapshotSchedule => "SnapshotSchedule",
            Self::Snapshot => "Snapshot",
            Self::Restore => "Restore",
            Self::RepositoryReplication => "RepositoryReplication",
            Self::SnapshotReplication => "SnapshotReplication",
            Self::Maintenance => "Maintenance",
        }
    }

    /// **Pure.** The kind an object reference names, or `None` for one this
    /// build does not know.
    pub fn parse(kind: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.kind_str() == kind)
    }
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

impl ObjectFinding {
    /// **Pure.** The object, as `Snapshot/media/nightly-1`.
    pub fn label(&self) -> String {
        object_path(self.kind.kind_str(), self.namespace.as_deref(), &self.name)
    }
}

/// One object of a kind this build does not know, with what was said about it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OtherObjectFinding {
    /// Its kind, as the cluster names it.
    pub kind: String,
    /// Its namespace; `None` for a cluster-scoped object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// Whether this object is part of why the check failed.
    pub severity: FindingSeverity,
    /// What is wrong with it.
    pub message: String,
    /// When it went wrong, when the check can date it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
}

impl OtherObjectFinding {
    /// **Pure.** The object, as `Teleport/media/nightly-1`.
    pub fn label(&self) -> String {
        object_path(&self.kind, self.namespace.as_deref(), &self.name)
    }
}

/// `Kind/namespace/name`, without the namespace for a cluster-scoped object.
fn object_path(kind: &str, namespace: Option<&str>, name: &str) -> String {
    match namespace {
        Some(ns) => format!("{kind}/{ns}/{name}"),
        None => format!("{kind}/{name}"),
    }
}

/// Which object a finding names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FindingTarget {
    /// Its kind.
    pub kind: FindingKind,
    /// Its namespace; `None` for a cluster-scoped object.
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
}

impl FindingTarget {
    pub(super) fn of(kind: FindingKind, meta: &kube::core::ObjectMeta) -> Self {
        Self {
            kind,
            namespace: meta.namespace.clone(),
            name: meta.name.clone().unwrap_or_default(),
        }
    }

    /// **Pure.** The object, as `Repository/media/nas`.
    pub(super) fn label(&self) -> String {
        object_path(self.kind.kind_str(), self.namespace.as_deref(), &self.name)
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
