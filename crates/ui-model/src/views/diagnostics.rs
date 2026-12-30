//! Diagnostic read models: the doctor report, the gate registry, and the
//! Kubernetes events shown next to an object.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::ObjectKind;
use crate::graph::GateSeverityView;

/// How much of the cluster one doctor check actually looked at.
///
/// A doctor run takes an optional namespace, and it narrows *some* checks and
/// not others — so a UI that prints "scoped to `media`" next to every row is
/// telling the operator something untrue about most of them. Which rows those
/// are is a fact about what each check reads, and the client had been keeping
/// its own copy of it. It was already wrong: `list_repos` lists `Repository`
/// inside the namespace but `ClusterRepository` cluster-wide, so the two
/// repository checks are neither purely one nor the other. That is what
/// [`Self::Mixed`] exists to say out loud.
///
/// A closed enum, so a check added later cannot ship without stating its
/// scope, and the SPA narrows it with the same machinery it uses for every
/// other generated enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum DoctorScopeView {
    /// Reads only namespaced objects, so a `?namespace=` run narrows this
    /// check completely and "scoped to `<ns>`" is the whole truth about it.
    Namespace,
    /// Reads installation-wide state — cluster-scoped objects, or the
    /// operator's own workloads — and a `?namespace=` run does not narrow it
    /// at all. Its verdict is about the installation, not about the namespace.
    Installation,
    /// Reads both: the namespaced objects are narrowed and the cluster-scoped
    /// ones are not, so the check's verdict may be driven by something outside
    /// the namespace the caller asked about.
    Mixed,
}

/// How one doctor check came out.
///
/// The variants serialize under their own names (`Pass`, `Warn`, `Fail`,
/// `NotPermitted`) — the first three are the strings this field carried while
/// it was a plain `String`, so nothing that already read them changes.
///
/// `NotPermitted` is its own outcome, not a kind of warning: the signed-in
/// user may not run the check, which says nothing about the cluster. It used
/// to arrive as a `Warn` whose message the SPA searched for a marker, and a
/// message that missed the marker read as a cluster problem (#798).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum DoctorOutcomeView {
    /// The check passed.
    Pass,
    /// The check found something worth reading that does not fail the run.
    Warn,
    /// The check failed.
    Fail,
    /// The signed-in user may not run the check; `denied` says which requests
    /// were refused.
    NotPermitted,
}

/// One request the API server refused the signed-in user while a doctor check
/// ran.
///
/// `sentence` and `fix` are written by the server (`kopiur_ops::doctor::Denial`)
/// — the same words `kubectl kopiur doctor` prints — so the SPA renders them
/// and composes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DoctorDenialView {
    /// The refused verb: `get`, `list` or `create`.
    pub verb: String,
    /// The resource, lowercase plural (`secrets`).
    pub resource: String,
    /// The namespace the request named; absent for a cluster-wide request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The problem, in plain words.
    pub sentence: String,
    /// The grant that lets the check run.
    pub fix: String,
}

/// One check from the doctor report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DoctorCheckView {
    /// Stable check identifier, e.g. `crds-installed`.
    pub check: String,
    /// Human-readable name of the check.
    pub title: String,
    /// How the check came out.
    pub outcome: DoctorOutcomeView,
    /// How much of the cluster this check read, so the UI can say truthfully
    /// what a namespace-scoped run covered instead of guessing from the title.
    pub scope: DoctorScopeView,
    /// What the check found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
    /// Why that is a problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// What to do about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    /// The objects the check found something wrong with, one entry each —
    /// the same findings `what` puts in one sentence. Empty for a check that
    /// is not about particular objects (the CRDs, the operator's own
    /// Deployments) and for one that found nothing.
    #[serde(default)]
    pub objects: Vec<DoctorObjectView>,
    /// The same, for objects of a kind this server build does not know — a
    /// newer operator can have one. They cannot be a [`DoctorObjectView`]
    /// (there is no [`ObjectKind`] to give them, and nothing to open), and
    /// they must not go unsaid: a client that lists a check's objects in
    /// place of its sentence would otherwise drop them.
    #[serde(default)]
    pub other_objects: Vec<DoctorOtherObjectView>,
    /// Every request this check made that the API server refused the
    /// signed-in user, whatever the outcome. Never empty on `NotPermitted`.
    /// A `Warn` or `Fail` lists what it could not read beside what it found.
    /// A `Pass` carries one only when the check got its answer another way,
    /// and then `note` says how.
    #[serde(default)]
    pub denied: Vec<DoctorDenialView>,
    /// One plain sentence to show beside the outcome when the check has
    /// something to add that is not a finding — today, a `Pass` on a
    /// credential Secret the user could not read but the controller connected
    /// with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One object a doctor check found something wrong with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DoctorObjectView {
    /// Its kind.
    pub kind: ObjectKind,
    /// Its namespace; absent for a cluster-scoped object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// `true` when this object is part of why the check failed; `false` when
    /// it is reported but does not count as red (a deliberate configuration,
    /// a failure older than the window).
    pub failing: bool,
    /// What is wrong with it, in the check's words.
    pub message: String,
    /// What to do, when the check knows something more specific than the
    /// message says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    /// RFC3339 instant it went wrong, when the check can date it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// One object a doctor check found something wrong with, of a kind this
/// server build does not know.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DoctorOtherObjectView {
    /// Its kind, as the cluster names it. Not an [`ObjectKind`]: this build
    /// has never heard of it.
    pub kind: String,
    /// Its namespace; absent for a cluster-scoped object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// `true` when this object is part of why the check failed.
    pub failing: bool,
    /// What is wrong with it, in the check's words.
    pub message: String,
    /// RFC3339 instant it went wrong, when the check can date it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// The full doctor report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DoctorReportView {
    /// Every check that ran, in report order.
    pub checks: Vec<DoctorCheckView>,
    /// The exit code `kubectl kopiur doctor` would have returned: `0` when no
    /// check failed — **warnings included** — and `1` when any check did.
    ///
    /// There is no third value. A warning deliberately is not a failure, and
    /// neither is a check the user was not permitted to run (a restricted
    /// kubeconfig must not report a broken cluster), so counting outcomes from
    /// `checks` is the only way to tell "all clear" from "could not fully
    /// verify".
    pub exit_code: u8,
    /// RFC3339 timestamp of when the report was produced.
    pub ran_at: String,
}

/// Static documentation for one gate the operator can apply, so the UI can
/// explain a gate it has never seen fire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GateDescriptor {
    /// The CRD kind this gate applies to.
    pub scope: String,
    /// The `status.conditions[].type` that carries the gate.
    pub condition: String,
    /// The `status` value that means "blocked" for this condition — `True` for
    /// some gates, `False` for others.
    pub blocked_status: String,
    /// The `reason` this gate writes.
    pub reason: String,
    /// How serious the gate is. The same type
    /// [`GateHit::severity`](crate::graph::GateHit::severity) carries, so the
    /// registry a gate is *documented* by and the hit it *produces* cannot
    /// describe it differently.
    pub severity: GateSeverityView,
}

/// One Kubernetes `Event`, projected for display next to the object it
/// concerns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct EventRow {
    /// RFC3339 timestamp of the event: its latest occurrence when it repeats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    /// `Normal` or `Warning`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#type: Option<String>,
    /// The event's machine-readable reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The event's human-readable message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The object the event concerns, as `Kind/namespace/name`.
    pub regarding: String,
}
