//! The check vocabulary: the closed [`DoctorCheck`] set, per-check [`Outcome`]
//! and [`Severity`], typed RBAC [`Denial`]s, and the [`CheckResult`] row.

use serde::Serialize;

use super::{ObjectFinding, OtherObjectFinding};
use crate::ctx::Scope;

/// Every check doctor performs. Closed enum: adding a check forces the runner
/// and the renderer to handle it. Eleven checks, run in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum DoctorCheck {
    /// All 9 kopiur CRDs are installed and serve `v1alpha1`.
    CrdsInstalled,
    /// The controller Deployment exists and has ready replicas.
    ControllerRunning,
    /// The webhook Deployment exists and has ready replicas (when installed).
    WebhookRunning,
    /// A live dry-run admission probe: an invalid SnapshotPolicy must be denied.
    WebhookAdmits,
    /// Every Repository/ClusterRepository is phase Ready and carries no
    /// repository-scoped structural gate (a held mass-deletion breaker).
    RepositoriesReady,
    /// Every repository's credential Secret(s) resolve.
    CredentialsPresent,
    /// Every SnapshotReplication's refs resolve to Ready repositories, none is
    /// silently suspended, none is `Failed`, and any identity-overlap
    /// condition the operator raised is surfaced.
    SnapshotReplications,
    /// No Snapshot/Restore/SnapshotSchedule/SnapshotPolicy is parked on a
    /// structural gate, and no Snapshot/Restore has been non-terminal longer
    /// than the threshold.
    NoStuckWork,
    /// No Snapshot/Restore failed within `--failure-lookback` (older retained
    /// failures warn instead).
    RecentFailures,
    /// The latest completed run of every SnapshotSchedule, SnapshotPolicy and
    /// Maintenance succeeded (`LastRunSucceeded` is not `False`), and no
    /// policy's in-force manual trigger `Failed`.
    RunOutcomes,
    /// No recent Warning events on kopiur objects.
    RecentWarnings,
}

impl DoctorCheck {
    /// Every check, in the order [`run_all`] runs them.
    ///
    /// Hand-written, because Rust cannot enumerate a plain enum — so this is the
    /// one list that could silently fall behind the type. Two things stop it:
    /// [`Self::title`] below is an exhaustive `match`, so a new variant does not
    /// compile until it is named there, and `every_check_is_in_all` asserts the
    /// array and the match agree. Callers that need to name "all the checks" —
    /// the run selector's refusal, the wire scope table — read this rather than
    /// writing the list out again.
    pub const ALL: [Self; 11] = [
        Self::CrdsInstalled,
        Self::ControllerRunning,
        Self::WebhookRunning,
        Self::WebhookAdmits,
        Self::RepositoriesReady,
        Self::CredentialsPresent,
        Self::SnapshotReplications,
        Self::NoStuckWork,
        Self::RecentFailures,
        Self::RunOutcomes,
        Self::RecentWarnings,
    ];

    /// Human title for the report line.
    pub fn title(self) -> &'static str {
        match self {
            Self::CrdsInstalled => "CRDs installed",
            Self::ControllerRunning => "controller running",
            Self::WebhookRunning => "webhook running",
            Self::WebhookAdmits => "webhook admission (live dry-run probe)",
            Self::RepositoriesReady => "repositories ready",
            Self::CredentialsPresent => "credential secrets present",
            Self::SnapshotReplications => "snapshot replications healthy",
            Self::NoStuckWork => "no blocked or stuck work",
            Self::RecentFailures => "no recent failed snapshots/restores",
            Self::RunOutcomes => "latest runs succeeded",
            Self::RecentWarnings => "recent warning events",
        }
    }

    /// **Pure.** The stable identifier for one check — its variant name in
    /// kebab-case, so `CrdsInstalled` becomes `crds-installed`.
    ///
    /// Derived from the variant name rather than written out per variant: the
    /// `Debug` name *is* the identifier, so the two cannot drift apart when a
    /// check is added or renamed. Every surface (the CLI's `-o json`, the web
    /// console's `?checks=` and its rows) names a check by this one function.
    pub fn id(self) -> String {
        let name = format!("{self:?}");
        let mut out = String::with_capacity(name.len() + 4);
        for (i, c) in name.char_indices() {
            if c.is_uppercase() {
                if i != 0 {
                    out.push('-');
                }
                out.extend(c.to_lowercase());
            } else {
                out.push(c);
            }
        }
        out
    }
}

/// How loudly one check's outcome counts, without its words. The one severity
/// every surface renders — the CLI's `ok`/`skip`/`warn`/`FAIL` column and the
/// web console's lamp are both exhaustive matches over this, so the two cannot
/// disagree about a check's colour for the same report (issue #695).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum Severity {
    /// The check passed.
    Pass,
    /// The caller may not run the check. Says nothing about the cluster.
    NotPermitted,
    /// Reported, never counted as red.
    Warn,
    /// The check failed; the run exits 1.
    Fail,
}

impl Severity {
    /// The wire label the console's `DoctorCheckView.outcome` carries.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "Pass",
            Self::NotPermitted => "NotPermitted",
            Self::Warn => "Warn",
            Self::Fail => "Fail",
        }
    }
}

/// One request the API server refused the caller (a 403).
///
/// The verb, resource and namespace travel as fields, and [`Self::sentence`]
/// and [`Self::fix`] are the only place their words are written, so the CLI
/// and the console say the same thing and neither has to recognise a denial by
/// reading a message (issue #798).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Denial {
    /// The refused verb: `get`, `list` or `create`.
    pub verb: &'static str,
    /// The resource, lowercase plural (`secrets`, `snapshotpolicies`).
    pub resource: String,
    /// The namespace the request named; `None` for a cluster-wide request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

impl Denial {
    /// A denial of `verb` on `resource`, cluster-wide or in `namespace`.
    pub fn new(verb: &'static str, resource: &str, namespace: Option<&str>) -> Self {
        Self {
            verb,
            resource: resource.to_string(),
            namespace: namespace.map(str::to_string),
        }
    }

    /// **Pure.** ` in namespace media`, or nothing for a cluster-wide request.
    fn place(&self) -> String {
        self.namespace
            .as_deref()
            .map(|ns| format!(" in namespace {ns}"))
            .unwrap_or_default()
    }

    /// **Pure.** The problem: `you may not get secrets in namespace media`.
    pub fn sentence(&self) -> String {
        format!(
            "you may not {} {}{}",
            self.verb,
            self.resource,
            self.place()
        )
    }

    /// **Pure.** The fix: the grant that lets the check run.
    pub fn fix(&self) -> String {
        format!(
            "grant `{}` on `{}`{} to run this check",
            self.verb,
            self.resource,
            self.place()
        )
    }
}

/// **Pure.** `denied` without repeats, first occurrence first.
pub(super) fn dedup_denials(denied: impl IntoIterator<Item = Denial>) -> Vec<Denial> {
    let mut out: Vec<Denial> = Vec::new();
    for denial in denied {
        if !out.contains(&denial) {
            out.push(denial);
        }
    }
    out
}

/// **Pure.** The scope one doctor run reads, from the namespace its caller
/// explicitly asked for.
///
/// Doctor diagnoses the **installation**, so with no explicit namespace it
/// reads every namespace — on every surface. The CLI used to take its scope
/// from the kubeconfig context's namespace like the listing commands do, so
/// `kubectl kopiur doctor` (context namespace `kopiur-system`) examined only
/// the operator's own namespace and reported `ok` for failures and warnings
/// the web console — which runs cluster-wide — showed in every other one
/// (issue #695). Both surfaces now call this with the namespace the user
/// *typed* (`-n` / `?namespace=`), never a defaulted one.
pub fn doctor_scope(explicit_namespace: Option<&str>) -> Scope {
    match explicit_namespace {
        Some(ns) => Scope::Namespace(ns.to_string()),
        None => Scope::All,
    }
}

/// Outcome of one check.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    /// All good.
    Pass,
    /// Could not fully verify, or a non-fatal observation; message says why.
    Warn(String),
    /// The caller may not run the check, so nothing was verified. One entry
    /// per refused request. Not a verdict on the cluster, and not a failure.
    NotPermitted(Vec<Denial>),
    /// Something is wrong; what/why/fix.
    Fail {
        /// What is broken.
        what: String,
        /// Why it matters / why it happens.
        why: String,
        /// How to fix it.
        fix: String,
    },
}

impl Outcome {
    /// **Pure.** This outcome's [`Severity`].
    pub fn severity(&self) -> Severity {
        match self {
            Self::Pass => Severity::Pass,
            Self::Warn(_) => Severity::Warn,
            Self::NotPermitted(_) => Severity::NotPermitted,
            Self::Fail { .. } => Severity::Fail,
        }
    }
}

/// One line of the doctor report.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    /// Which check.
    pub check: DoctorCheck,
    /// What happened.
    pub outcome: Outcome,
    /// The objects the outcome is about, one entry each, for a reader that
    /// wants to point at them rather than re-read the sentence. Only the
    /// object-scoped checks fill it; the outcome's text stays the report.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<ObjectFinding>,
    /// Objects of a kind this build does not know, which a newer operator can
    /// have. They cannot be an [`ObjectFinding`], and must not go unsaid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_objects: Vec<OtherObjectFinding>,
    /// Every request this check made that the API server refused the caller,
    /// whatever the outcome. An [`Outcome::NotPermitted`] repeats its own list
    /// here; a `Warn` or `Fail` lists what it could not read beside what it
    /// found; a `Pass` lists one only in the single case
    /// [`credentials_outcome`] documents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied: Vec<Denial>,
    /// One plain sentence to show beside the outcome, when the check has
    /// something to add that is not a finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl CheckResult {
    /// A check whose outcome names no object.
    pub fn new(check: DoctorCheck, outcome: Outcome) -> Self {
        Self::with_denials(check, outcome, Vec::new(), Vec::new())
    }

    /// **Pure.** A check's result from its verdict and the requests it was
    /// refused while reaching it.
    ///
    /// This is where the rule lives: **a `Pass` plus any denial is
    /// `NotPermitted`**, because a kind nobody could read is not a kind
    /// anybody verified. A `Warn` or `Fail` keeps its verdict and carries the
    /// denials beside it.
    pub fn with_denials(
        check: DoctorCheck,
        outcome: Outcome,
        objects: Vec<ObjectFinding>,
        denied: Vec<Denial>,
    ) -> Self {
        let (outcome, denied) = match outcome {
            Outcome::NotPermitted(own) => {
                let all = dedup_denials(own.into_iter().chain(denied));
                (Outcome::NotPermitted(all.clone()), all)
            }
            Outcome::Pass => {
                let all = dedup_denials(denied);
                if all.is_empty() {
                    (Outcome::Pass, all)
                } else {
                    (Outcome::NotPermitted(all.clone()), all)
                }
            }
            verdict @ (Outcome::Warn(_) | Outcome::Fail { .. }) => (verdict, dedup_denials(denied)),
        };
        Self {
            check,
            outcome,
            objects,
            other_objects: Vec::new(),
            denied,
            note: None,
        }
    }
}
