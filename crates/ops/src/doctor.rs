//! Health diagnosis: the checks behind `kubectl kopiur doctor` — CRDs,
//! operator and webhook health (including a live admission probe), repository
//! readiness, credential Secrets, blocked/stuck work, recent failures, and
//! recent warnings. Every check lands in a closed enum and produces Pass /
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

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Secret;
use k8s_openapi::api::events::v1::Event;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{PhaseLabel, RepositoryKind};
use kopiur_api::creds::mover_creds_secret_refs;
use kopiur_api::gates::{GateScope, GateSeverity, STRUCTURAL_GATES, StructuralGate};
use kopiur_api::{
    ClusterRepository, Repository, Restore, RestorePhase, Snapshot, SnapshotPhase, SnapshotPolicy,
    SnapshotSchedule,
};
use kube::ResourceExt;
use kube::api::{Api, ListParams, PostParams};
use kube::core::CustomResourceExt as KubeCustomResourceExt;
use serde::Serialize;

use crate::conditions::{failing_since, transition_time};
use crate::ctx::{OpsCtx, Scope};

/// Every check doctor performs. Closed enum: adding a check forces the runner
/// and the renderer to handle it. Ten checks, run in this order.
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
    pub const ALL: [Self; 10] = [
        Self::CrdsInstalled,
        Self::ControllerRunning,
        Self::WebhookRunning,
        Self::WebhookAdmits,
        Self::RepositoriesReady,
        Self::CredentialsPresent,
        Self::SnapshotReplications,
        Self::NoStuckWork,
        Self::RecentFailures,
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
fn dedup_denials(denied: impl IntoIterator<Item = Denial>) -> Vec<Denial> {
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
            denied,
            note: None,
        }
    }
}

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
struct FindingTarget {
    kind: FindingKind,
    namespace: Option<String>,
    name: String,
}

impl FindingTarget {
    fn of(kind: FindingKind, meta: &kube::core::ObjectMeta) -> Self {
        Self {
            kind,
            namespace: meta.namespace.clone(),
            name: meta.name.clone().unwrap_or_default(),
        }
    }

    fn finding(&self, severity: FindingSeverity, message: String) -> ObjectFinding {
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

/// The fix line for every "this plugin is older than the server" verdict, so
/// the three skew paths (an undecodable list, an unknown phase, an unregistered
/// gate reason) tell the user the same thing.
const UPGRADE_PLUGIN_FIX: &str = "upgrade the plugin to the operator's version (`kubectl krew upgrade kopiur`) and re-run doctor";

/// **Pure.** A kube error in a few words: `403 Forbidden`, or
/// `500 InternalError: etcd timeout`.
///
/// Never `{e}` on an API error: that prints the whole `Status` struct, which
/// is what put a `Status { status: Some(Failure), … }` dump in the console's
/// doctor report (issue #798).
fn short_kube_error(e: &kube::Error) -> String {
    match e {
        kube::Error::Api(status) => {
            let head = format!("{} {}", status.code, status.reason);
            if status.message.is_empty() {
                head.trim().to_string()
            } else {
                format!("{}: {}", head.trim(), status.message)
            }
        }
        other => other.to_string(),
    }
}

/// **Pure.** Whether the API server refused the request (a 403).
fn is_forbidden(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(status) if status.code == 403)
}

/// The namespace a scoped listing names; `None` when it reads every namespace.
fn scope_namespace(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::All => None,
        Scope::Namespace(ns) => Some(ns),
    }
}

/// Map a kube error on a check into an outcome.
///
/// A refused request is [`Outcome::NotPermitted`] naming the verb, resource
/// and namespace; a transport failure is a `Warn`. Neither crashes the run:
/// doctor must work on a restricted kubeconfig.
///
/// A **decode** failure is neither: it means the API server is serving a shape
/// this plugin cannot read, so every object of that kind silently vanished from
/// the checks that follow. Reporting "could not verify" for a whole kind and
/// still exiting 0 is the #359 failure mode one level up, so it is a Fail.
fn degraded_for(
    verb: &'static str,
    resource: &str,
    namespace: Option<&str>,
    e: &kube::Error,
) -> Outcome {
    match e {
        kube::Error::SerdeError(se) => Outcome::Fail {
            what: format!("cannot decode the {resource} this cluster serves: {se}"),
            why: "the operator is newer than this plugin (or mid-upgrade), so none of these \
                  objects could be checked"
                .into(),
            fix: UPGRADE_PLUGIN_FIX.into(),
        },
        forbidden if is_forbidden(forbidden) => {
            Outcome::NotPermitted(vec![Denial::new(verb, resource, namespace)])
        }
        other => Outcome::Warn(format!(
            "cannot {verb} {resource}: {}",
            short_kube_error(other)
        )),
    }
}

/// The 9 CRD names doctor expects, from the same types the plugin is built
/// against (so "installed" means "this plugin's schema vintage exists").
fn expected_crds() -> Vec<(String, CustomResourceDefinition)> {
    fn entry<K: KubeCustomResourceExt>() -> (String, CustomResourceDefinition) {
        let crd = K::crd();
        (crd.metadata.name.clone().unwrap_or_default(), crd)
    }
    vec![
        entry::<Repository>(),
        entry::<ClusterRepository>(),
        entry::<SnapshotPolicy>(),
        entry::<Snapshot>(),
        entry::<kopiur_api::SnapshotSchedule>(),
        entry::<Restore>(),
        entry::<kopiur_api::Maintenance>(),
        entry::<kopiur_api::RepositoryReplication>(),
        entry::<kopiur_api::SnapshotReplication>(),
    ]
}

/// Top-level `spec` fields of the plugin's compiled-in `v1alpha1` schema that
/// the LIVE CRD lacks — the "stale CRD schema" signal. **Pure.**
///
/// Why this matters: Helm never upgrades the chart's `crds/` directory, so an
/// operator upgrade can leave old CRD schemas behind — and the apiserver then
/// silently PRUNES any new spec field from applied objects. For
/// `SnapshotPolicy.spec.repositories` the prune is at least loud downstream
/// (the webhook refuses the neither-field shape), but for most fields it is a
/// silent no-op, which is why doctor checks the live schema directly. One
/// direction only: a live CRD with EXTRA fields (cluster newer than the
/// plugin) is fine, matching the newer-CRD tolerance elsewhere in doctor.
fn missing_spec_fields(
    expected: &CustomResourceDefinition,
    live: &CustomResourceDefinition,
) -> Vec<String> {
    fn spec_field_names(crd: &CustomResourceDefinition) -> Option<BTreeSet<String>> {
        let version = crd
            .spec
            .versions
            .iter()
            .find(|v| v.name == kopiur_api::VERSION)?;
        let schema = version.schema.as_ref()?.open_api_v3_schema.as_ref()?;
        let spec = schema.properties.as_ref()?.get("spec")?;
        Some(spec.properties.as_ref()?.keys().cloned().collect())
    }
    let Some(expected_fields) = spec_field_names(expected) else {
        return Vec::new();
    };
    match spec_field_names(live) {
        // No readable v1alpha1 spec schema at all: everything is missing.
        None => expected_fields.into_iter().collect(),
        Some(live_fields) => expected_fields.difference(&live_fields).cloned().collect(),
    }
}

async fn check_crds(ctx: &OpsCtx) -> Outcome {
    let api: Api<CustomResourceDefinition> = Api::all(ctx.client.clone());
    let mut missing = Vec::new();
    for (name, expected) in expected_crds() {
        match api.get_opt(&name).await {
            Ok(Some(crd)) => {
                let serves_v1alpha1 = crd
                    .spec
                    .versions
                    .iter()
                    .any(|v| v.name == kopiur_api::VERSION && v.served);
                if !serves_v1alpha1 {
                    return Outcome::Fail {
                        what: format!("CRD {name} does not serve {}", kopiur_api::VERSION),
                        why: "this plugin (and the operator) speak v1alpha1 only".into(),
                        fix: "upgrade the kopiur CRDs (helm upgrade, or apply deploy/crds/)".into(),
                    };
                }
                let stale = missing_spec_fields(&expected, &crd);
                if !stale.is_empty() {
                    return Outcome::Fail {
                        what: format!(
                            "CRD {name} schema is stale: missing spec field(s) {}",
                            stale.join(", ")
                        ),
                        why: "Helm does not upgrade CRDs, so the API server drops these fields \
                              from every object you apply"
                            .into(),
                        fix: "kubectl apply --server-side -f deploy/crds/ (or your GitOps CRD \
                              upgrade path)"
                            .into(),
                    };
                }
            }
            Ok(None) => missing.push(name),
            Err(e) => return degraded_for("get", "customresourcedefinitions", None, &e),
        }
    }
    if missing.is_empty() {
        Outcome::Pass
    } else {
        Outcome::Fail {
            what: format!("missing CRD(s): {}", missing.join(", ")),
            why: "without the CRDs the API server rejects every kopiur object".into(),
            fix:
                "install kopiur (helm install kopiur oci://ghcr.io/home-operations/charts/kopiur) \
                  or apply deploy/crds/"
                    .into(),
        }
    }
}

/// **Pure.** The "nothing matched" text for a Deployment lookup, naming WHERE
/// we looked. A caller that pinned the operator namespace searched only there,
/// and the unqualified wording would send the reader hunting cluster-wide for
/// something we never asked about.
fn deployment_not_found(
    component: &str,
    operator_namespace: Option<&str>,
    selector: &str,
) -> String {
    match operator_namespace {
        Some(ns) => {
            format!("no {component} Deployment found in namespace {ns} (label {selector})")
        }
        None => format!("no {component} Deployment found (label {selector})"),
    }
}

/// Find kopiur Deployments by the chart's labels — across namespaces, or in
/// `operator_namespace` when the caller already knows where the operator runs.
/// Returns the outcome plus whether the Deployment EXISTS at all (the admission
/// probe gates on existence — a present-but-unready webhook should be probed,
/// since that is exactly when "failed calling webhook" surfaces).
async fn check_deployment(
    ctx: &OpsCtx,
    operator_namespace: Option<&str>,
    component: &str,
    required: bool,
) -> (Outcome, bool) {
    let api: Api<Deployment> = match operator_namespace {
        Some(ns) => Api::namespaced(ctx.client.clone(), ns),
        None => Api::all(ctx.client.clone()),
    };
    let selector = format!("app.kubernetes.io/name=kopiur,app.kubernetes.io/component={component}");
    let listed = match api.list(&ListParams::default().labels(&selector)).await {
        Ok(l) => l,
        Err(e) => {
            return (
                degraded_for("list", "deployments", operator_namespace, &e),
                true,
            );
        }
    };
    let missing = deployment_not_found(component, operator_namespace, &selector);
    let Some(deploy) = listed.items.first() else {
        if !required {
            return (
                Outcome::Warn(format!("{missing}; skipped if not installed")),
                false,
            );
        }
        return (
            Outcome::Fail {
                what: missing,
                why: "without the controller nothing reconciles — backups will not run".into(),
                fix: "install kopiur (helm install …) or check the release's namespace".into(),
            },
            false,
        );
    };
    let ready = deploy
        .status
        .as_ref()
        .and_then(|s| s.ready_replicas)
        .unwrap_or(0);
    let outcome = if ready >= 1 {
        Outcome::Pass
    } else {
        Outcome::Fail {
            what: format!(
                "{component} Deployment {}/{} has 0 ready replicas",
                deploy.metadata.namespace.clone().unwrap_or_default(),
                deploy.name_any()
            ),
            why: "the pods are not Ready (crash loop, image pull, scheduling, …)".into(),
            fix: format!(
                "kubectl -n {} describe deploy/{} and check the pod events/logs",
                deploy.metadata.namespace.clone().unwrap_or_default(),
                deploy.name_any()
            ),
        }
    };
    (outcome, true)
}

/// Live admission probe: a dry-run create of a deliberately-invalid
/// SnapshotPolicy. Denied = the webhook intercepts (healthy); admitted = it is
/// not intercepting; transport error = broken wiring. Zero cluster mutation
/// (server-side dryRun).
async fn check_webhook_admission(ctx: &OpsCtx, webhook_installed: bool) -> Outcome {
    if !webhook_installed {
        return Outcome::Warn(
            "webhook not installed; specs are only checked by the controller, not at apply time"
                .into(),
        );
    }
    let ns = ctx.namespace.as_str();
    let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), ns);
    // Invalid on purpose: a ClusterRepository ref must not carry a namespace
    // (api::validate refuses it; shared by webhook and controller).
    let invalid: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": "kopiur-doctor-probe", "namespace": ns },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": "x", "namespace": "not-allowed" },
            "sources": [ { "pvc": { "name": "x" } } ]
        }
    }))
    .expect("probe fixture");
    // The probe never persists anything (server-side `dryRun`), so the context's
    // field manager only ever shows up in an apiserver audit entry — but it
    // still names which front end ran the probe.
    let params = PostParams {
        dry_run: true,
        field_manager: Some(ctx.field_manager.clone()),
    };
    let result = api.create(&params, &invalid).await;
    classify_admission_probe(result.as_ref().map(|_| ()), ns)
}

/// **Pure.** What the admission probe's answer means. `namespace` is where the
/// dry run was sent.
///
/// The order matters. A webhook denial can arrive as a 403, so the two
/// "denied the request" arms and the "failed calling webhook" arm are read
/// before the 403 arm: only a refusal that is none of those is the caller
/// lacking `create`.
pub fn classify_admission_probe(result: Result<(), &kube::Error>, namespace: &str) -> Outcome {
    let message = match result {
        Err(kube::Error::Api(status)) => status.message.as_str(),
        Ok(()) | Err(_) => "",
    };
    let denied_by_a_webhook = message.contains("denied the request");
    match result {
        // Denied BY KOPIUR's webhook: reachable and validating. Healthy. (The
        // apiserver names the denying webhook; a Kyverno/OPA denial must not
        // mask a broken kopiur webhook behind failurePolicy: Ignore.)
        Err(_) if denied_by_a_webhook && message.contains("kopiur") => Outcome::Pass,
        Err(_) if denied_by_a_webhook => Outcome::Warn(format!(
            "a non-kopiur webhook denied the probe, so kopiur's webhook could not be \
             checked: {message}"
        )),
        // Admitted: the webhook did NOT intercept an invalid object.
        Ok(()) => Outcome::Fail {
            what: "an invalid SnapshotPolicy passed admission (dry-run)".into(),
            why: "the webhook is not checking kopiur objects, so bad specs fail later instead \
                  of at apply time"
                .into(),
            fix: "check the ValidatingWebhookConfiguration, the webhook Service, and the \
                  webhook pod logs"
                .into(),
        },
        // Webhook wired but unreachable: the failurePolicy surfaces as an error.
        Err(_) if message.contains("failed calling webhook") => Outcome::Fail {
            what: "the API server cannot call the kopiur webhook".into(),
            why: format!("admission requests error instead of validating: {message}"),
            fix: "check the webhook Service, the CA bundle, and the webhook pod logs \
                  (kubectl -n <ns> logs deploy/<release>-webhook)"
                .into(),
        },
        Err(e) if is_forbidden(e) => Outcome::NotPermitted(vec![Denial::new(
            "create",
            "snapshotpolicies",
            Some(namespace),
        )]),
        Err(e) => Outcome::Warn(format!(
            "admission probe inconclusive: {}",
            short_kube_error(e)
        )),
    }
}

/// The facts about one `Repository`/`ClusterRepository` the repository-scoped
/// checks read, flattened so both kinds go through one code path.
pub struct RepoSummary {
    /// Which of the two repository kinds this is.
    pub kind: RepositoryKind,
    /// The object's name.
    pub name: String,
    /// Its namespace; `None` for a cluster-scoped `ClusterRepository`.
    pub namespace: Option<String>,
    /// `status.phase`, as its label string; `None` when no status was written.
    pub phase: Option<String>,
    /// The `Ready` condition's message, quoted verbatim in every report line.
    pub ready_message: Option<String>,
    /// The repository's full condition list, so the repository-scoped rows of
    /// the shared gate registry (the mass-deletion breaker) are checked here
    /// rather than only where the *phase* happens to notice something.
    pub conditions: Vec<Condition>,
    /// `spec.backend`, for resolving the credential Secret references.
    pub backend: kopiur_api::Backend,
    /// `spec.encryption`, for the same reason.
    pub encryption: kopiur_api::common::Encryption,
    /// What the controller recorded about its last connect, for
    /// [`connect_evidence`].
    pub connect: ConnectRecord,
}

/// The fields of a repository's object that say whether the controller has
/// connected to it with the credentials its current spec names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectRecord {
    /// `metadata.generation`.
    pub generation: Option<i64>,
    /// `status.observedGeneration`.
    pub observed_generation: Option<i64>,
    /// `status.resolvedCredentialVersion`: the password Secret's
    /// `resourceVersion` at the controller's last connect attempt.
    pub resolved_credential_version: Option<String>,
    /// `spec.suspend`. A suspended repository stamps `observedGeneration`
    /// without connecting.
    pub suspended: bool,
}

/// What a repository's own status proves about its credential Secrets, for a
/// caller who may not read them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectEvidence {
    /// Nothing the caller can rely on.
    None,
    /// The controller connected with the Secret for the current spec.
    Connected {
        /// When the repository last became `Ready`, if its condition says.
        ready_since: Option<DateTime<Utc>>,
    },
}

/// **Pure.** What `repo`'s status proves: that the controller connected to it,
/// for its current spec, with the credentials it loaded.
///
/// Evidence is all of: phase `Ready`, `observedGeneration` equal to
/// `metadata.generation`, `resolvedCredentialVersion` set, and not suspended.
/// The controller records that version on both of its connect paths: its own
/// in-process connect (a `filesystem` backend with no `volume`) and a
/// successful bootstrap mover Job (every other backend).
///
/// This is about the repository. Whether it covers one particular Secret is
/// [`secret_evidence`]'s question: only a Secret the proving connect actually
/// loaded is covered.
pub fn connect_evidence(repo: &RepoSummary) -> ConnectEvidence {
    let record = &repo.connect;
    let current = record.generation.is_some() && record.observed_generation == record.generation;
    let connected = record
        .resolved_credential_version
        .as_deref()
        .is_some_and(|v| !v.is_empty());
    if repo.phase.as_deref() != Some("Ready") || !current || !connected || record.suspended {
        return ConnectEvidence::None;
    }
    let ready_since = repo
        .conditions
        .iter()
        .find(|c| c.type_ == kopiur_api::consts::READY_CONDITION && c.status == "True")
        .and_then(transition_time);
    ConnectEvidence::Connected { ready_since }
}

/// Which of a repository's credential references a Secret is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretRole {
    /// `encryption.passwordSecretRef` (and a backend-auth reference of the
    /// same name, which is the same reference to a mover).
    Password,
    /// The backend's own auth Secret, when it is a different name.
    BackendAuth,
}

/// **Pure.** Whether the controller connects to this backend in its own
/// process rather than in a mover Job: a `filesystem` backend with no `volume`.
/// Exhaustive, so a new backend must say which path it takes.
fn connects_in_process(backend: &kopiur_api::Backend) -> bool {
    use kopiur_api::Backend as B;
    match backend {
        B::Filesystem(fs) => fs.volume.is_none(),
        B::S3(_)
        | B::Azure(_)
        | B::Gcs(_)
        | B::B2(_)
        | B::Sftp(_)
        | B::WebDav(_)
        | B::Rclone(_)
        | B::Gdrive(_) => false,
    }
}

/// **Pure.** The namespace the controller's proving connect loaded this
/// repository's credential Secrets from, by name. `None` when it cannot be
/// known (a `ClusterRepository` password reference with no namespace, and no
/// operator namespace to default it to).
///
/// This mirrors the controller, it does not decide anything:
///
/// - `Repository`, mover Job: the Job runs in the repository's namespace and
///   loads every credential Secret from there.
/// - `Repository`, in-process: the controller reads the password Secret from
///   the reference's namespace, else the repository's.
/// - `ClusterRepository`, either path: the password reference's namespace, else
///   the operator's. The bootstrap Job runs there and loads **every** credential
///   Secret from there by name — including a backend-auth Secret whose own
///   reference names a different namespace.
pub fn connect_namespace(repo: &RepoSummary, operator_namespace: Option<&str>) -> Option<String> {
    let password_ns = repo.encryption.password_secret_ref.namespace.as_deref();
    let loaded = match repo.kind {
        RepositoryKind::Repository if connects_in_process(&repo.backend) => {
            password_ns.or(repo.namespace.as_deref())
        }
        RepositoryKind::Repository => repo.namespace.as_deref(),
        RepositoryKind::ClusterRepository => password_ns.or(operator_namespace),
    };
    loaded.map(str::to_string)
}

/// **Pure.** The namespace doctor looks for one credential Secret in.
///
/// A namespaced `Repository`'s references default to its own namespace. A
/// `ClusterRepository`'s password reference defaults to the operator's
/// namespace, as the controller does (`cluster_secret_namespace`); its
/// backend-auth reference has no such default, so one without a namespace
/// resolves to none.
pub fn secret_namespace(
    repo: &RepoSummary,
    role: SecretRole,
    reference_namespace: Option<&str>,
    operator_namespace: Option<&str>,
) -> Option<String> {
    let resolved = match (repo.kind, role) {
        (RepositoryKind::Repository, SecretRole::Password | SecretRole::BackendAuth) => {
            reference_namespace.or(repo.namespace.as_deref())
        }
        (RepositoryKind::ClusterRepository, SecretRole::Password) => {
            reference_namespace.or(operator_namespace)
        }
        (RepositoryKind::ClusterRepository, SecretRole::BackendAuth) => reference_namespace,
    };
    resolved.map(str::to_string)
}

/// **Pure.** What the repository's evidence proves about ONE Secret: the
/// repository's evidence, when the Secret doctor is looking at is the object
/// the proving connect loaded; nothing otherwise.
///
/// The connect loads Secrets by name from one namespace
/// ([`connect_namespace`]), so the Secret is that object exactly when doctor
/// resolves it to that namespace. A `ClusterRepository` backend-auth reference
/// naming another namespace fails this: the bootstrap loaded a Secret of that
/// name from the password Secret's namespace, not the one the reference names.
pub fn secret_evidence(
    repository: ConnectEvidence,
    looked_in: Option<&str>,
    loaded_from: Option<&str>,
) -> ConnectEvidence {
    match (looked_in, loaded_from) {
        (Some(looked), Some(loaded)) if looked == loaded => repository,
        (Some(_) | None, Some(_) | None) => ConnectEvidence::None,
    }
}

impl RepoSummary {
    /// `Repository/nas` — the identity used in every message about this repo.
    fn label(&self) -> String {
        format!("{:?}/{}", self.kind, self.name)
    }

    fn target(&self) -> FindingTarget {
        FindingTarget {
            kind: self.kind.into(),
            namespace: self.namespace.clone(),
            name: self.name.clone(),
        }
    }
}

fn ready_message(conditions: &[Condition]) -> Option<String> {
    conditions
        .iter()
        .find(|c| c.type_ == kopiur_api::consts::READY_CONDITION)
        .map(|c| c.message.clone())
}

/// Summarize a namespaced `Repository`. Pure (so the gate arm of
/// [`check_repos_ready`] is unit-testable from a JSON fixture).
fn summarize_repository(r: &Repository) -> RepoSummary {
    let conditions = r
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    RepoSummary {
        kind: RepositoryKind::Repository,
        name: r.name_any(),
        namespace: r.metadata.namespace.clone(),
        phase: r
            .status
            .as_ref()
            .and_then(|s| s.phase.as_ref())
            .map(|p| p.label().to_string()),
        ready_message: ready_message(&conditions),
        conditions,
        backend: r.spec.backend.clone(),
        encryption: r.spec.encryption.clone(),
        connect: ConnectRecord {
            generation: r.metadata.generation,
            observed_generation: r.status.as_ref().and_then(|s| s.observed_generation),
            resolved_credential_version: r
                .status
                .as_ref()
                .and_then(|s| s.resolved_credential_version.clone()),
            suspended: r.spec.suspend,
        },
    }
}

/// Summarize a cluster-scoped `ClusterRepository`. Pure.
fn summarize_cluster_repository(r: &ClusterRepository) -> RepoSummary {
    let conditions = r
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    RepoSummary {
        kind: RepositoryKind::ClusterRepository,
        name: r.name_any(),
        namespace: None,
        phase: r
            .status
            .as_ref()
            .and_then(|s| s.phase.as_ref())
            .map(|p| p.label().to_string()),
        ready_message: ready_message(&conditions),
        conditions,
        backend: r.spec.backend.clone(),
        encryption: r.spec.encryption.clone(),
        connect: ConnectRecord {
            generation: r.metadata.generation,
            observed_generation: r.status.as_ref().and_then(|s| s.observed_generation),
            resolved_credential_version: r
                .status
                .as_ref()
                .and_then(|s| s.resolved_credential_version.clone()),
            suspended: r.spec.suspend,
        },
    }
}

/// Every `Repository` in scope plus every `ClusterRepository`, summarized. The
/// listing failing is an [`Outcome`] (not permitted, or a warning), not a hard
/// error: a kubeconfig that cannot list repositories still deserves the rest of
/// doctor.
pub async fn list_repos(ctx: &OpsCtx) -> Result<Vec<RepoSummary>, Outcome> {
    let api: Api<Repository> = match &ctx.scope {
        Scope::All => Api::all(ctx.client.clone()),
        Scope::Namespace(ns) => Api::namespaced(ctx.client.clone(), ns),
    };
    let namespace = scope_namespace(&ctx.scope);
    let mut repos: Vec<RepoSummary> = match api.list(&ListParams::default()).await {
        Ok(listed) => listed.items.iter().map(summarize_repository).collect(),
        Err(e) => return Err(degraded_for("list", "repositories", namespace, &e)),
    };
    let api: Api<ClusterRepository> = Api::all(ctx.client.clone());
    match api.list(&ListParams::default()).await {
        Ok(listed) => repos.extend(listed.items.iter().map(summarize_cluster_repository)),
        Err(e) => return Err(degraded_for("list", "clusterrepositories", None, &e)),
    }
    Ok(repos)
}

/// Repositories that are not `Ready`, **plus** repositories carrying a
/// repository-scoped structural gate. Pure.
///
/// The gate arm matters independently of the phase: the mass-deletion breaker
/// holds every pending Snapshot deletion for a repository that is otherwise
/// perfectly `Ready`, so a phase-only check reports green while a whole
/// deletion wave is frozen awaiting an acknowledgement.
pub fn check_repos_ready(repos: &[RepoSummary]) -> Outcome {
    repos_ready(repos).0
}

/// [`check_repos_ready`], with one [`ObjectFinding`] per repository it names.
/// Pure.
pub fn repos_ready(repos: &[RepoSummary]) -> (Outcome, Vec<ObjectFinding>) {
    let mut fails: Vec<String> = Vec::new();
    let mut warns: Vec<String> = Vec::new();
    let mut objects: Vec<ObjectFinding> = Vec::new();
    for r in repos {
        let target = r.target();
        if r.phase.as_deref() != Some("Ready") {
            let state = format!(
                "{}{}",
                r.phase.as_deref().unwrap_or("no status"),
                r.ready_message
                    .as_deref()
                    .map(|m| format!(": {m}"))
                    .unwrap_or_default()
            );
            fails.push(format!("{} ({state})", r.label()));
            objects.push(target.finding(FindingSeverity::Fail, format!("not Ready ({state})")));
        }
        match first_gate(&r.conditions, GateScope::covers_repository) {
            Some(GateHit::Known(gate, cond)) => {
                let detail = describe_gate(gate, cond);
                let line = format!("{}: {detail}", r.label());
                let mut finding = target.finding(gate.severity.into(), detail);
                finding.at = transition_time(cond);
                objects.push(finding);
                match gate.severity {
                    GateSeverity::Fail => fails.push(line),
                    GateSeverity::Warn => warns.push(line),
                }
            }
            // The hint is inlined rather than left to a `fix:` line: this is the
            // only unregistered-gate report whose finding carries no per-class
            // fix (the Warn outcome is just these lines, and when a Fail is also
            // present they are folded into ITS fix, which is about condition
            // messages). Without it the reader is told about the skew and not
            // what to do about it. The stuck-work path says the same thing in
            // `StuckKind::fix`, so it is not repeated in the shared describer.
            Some(GateHit::Unregistered(cond)) => {
                let detail = describe_unregistered_gate(cond);
                warns.push(format!("{}: {detail} — {UPGRADE_PLUGIN_FIX}", r.label()));
                let mut finding = target.finding(FindingSeverity::Warn, detail);
                finding.fix = Some(UPGRADE_PLUGIN_FIX.into());
                finding.at = transition_time(cond);
                objects.push(finding);
            }
            None => {}
        }
    }
    if !fails.is_empty() {
        // The warn-level findings are still listed — a Fail elsewhere must not
        // swallow the ReadOnly/unknown-reason lines a reader needs to see.
        fails.extend(warns);
        let outcome = Outcome::Fail {
            what: format!("repositories not Ready or blocked: {}", fails.join("; ")),
            why: "backups and restores cannot run against an unready or blocked repository".into(),
            fix: "follow the condition message above; `kubectl describe` the repository for \
                  events"
                .into(),
        };
        return (outcome, objects);
    }
    if warns.is_empty() {
        (Outcome::Pass, objects)
    } else {
        (Outcome::Warn(warns.join("; ")), objects)
    }
}

/// What one read of a credential Secret found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretProbe {
    /// The Secret exists.
    Present,
    /// The Secret does not exist (or its reference names no namespace).
    Missing,
    /// The API server refused the read (403). The Secret may or may not exist.
    Denied,
    /// The read failed some other way; the short error.
    Unreadable(String),
}

/// One credential Secret a repository references, and what reading it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialRow {
    /// The referencing repository, as `Repository/nas`.
    pub repository: String,
    /// The Secret's namespace; `None` when the reference resolves to none.
    pub namespace: Option<String>,
    /// The Secret's name.
    pub name: String,
    /// What the read found.
    pub probe: SecretProbe,
    /// What the repository's status proves about **this** Secret
    /// ([`secret_evidence`]).
    pub evidence: ConnectEvidence,
}

impl CredentialRow {
    /// `media/nas-pw`.
    fn secret(&self) -> String {
        format!(
            "{}/{}",
            self.namespace.as_deref().unwrap_or_default(),
            self.name
        )
    }

    fn denial(&self) -> Denial {
        Denial::new("get", "secrets", self.namespace.as_deref())
    }
}

/// **Pure.** The line for a missing Secret, in the words this check has
/// always used.
fn missing_secret_line(row: &CredentialRow) -> String {
    match &row.namespace {
        Some(ns) => format!("{}: secret {ns}/{} not found", row.repository, row.name),
        None => format!(
            "{}: secret {:?} has no namespace (set one on the ClusterRepository's reference)",
            row.repository, row.name
        ),
    }
}

/// **Pure.** The note on a `Pass` whose Secrets the caller could not read but
/// the controller connected with.
fn covered_note(covered: &[&CredentialRow]) -> String {
    match covered {
        [row] => {
            let since = match row.evidence {
                ConnectEvidence::Connected {
                    ready_since: Some(at),
                } => format!(" ({} Ready since {})", row.repository, at.to_rfc3339()),
                ConnectEvidence::Connected { ready_since: None } | ConnectEvidence::None => {
                    String::new()
                }
            };
            format!(
                "Secret {} is not readable by you; the controller connected with it{since}",
                row.secret()
            )
        }
        rows => format!(
            "{} Secrets are not readable by you; the controller connected with each",
            rows.len()
        ),
    }
}

/// **Pure.** The credentials check's result from one row per Secret reference.
///
/// - any `Missing` → `Fail`;
/// - else any `Unreadable` → `Warn`;
/// - else no `Denied` → `Pass`;
/// - else every `Denied` row has [`ConnectEvidence::Connected`] → `Pass`
///   **that still carries `denied` and a `note`**;
/// - else → `NotPermitted`, with a `note` naming the Secrets nothing vouches for.
///
/// The fourth arm is the one exception to "a `Pass` plus any denial is
/// `NotPermitted`" ([`CheckResult::with_denials`]): the caller could not read
/// the Secret, but the controller did and connected with it, so the check has
/// its answer from someone who could look. The denial stays on the row so a
/// reader can tell this `Pass` from one where the Secret was really read.
pub fn credentials_outcome(rows: &[CredentialRow]) -> CheckResult {
    let check = DoctorCheck::CredentialsPresent;
    let with = |probe: fn(&SecretProbe) -> bool| -> Vec<&CredentialRow> {
        rows.iter().filter(|row| probe(&row.probe)).collect()
    };
    let denied_rows = with(|p| matches!(p, SecretProbe::Denied));
    let denied: Vec<Denial> = denied_rows.iter().map(|row| row.denial()).collect();

    let missing = with(|p| matches!(p, SecretProbe::Missing));
    if !missing.is_empty() {
        let lines: Vec<String> = missing.iter().map(|row| missing_secret_line(row)).collect();
        let outcome = Outcome::Fail {
            what: format!("missing credential Secret(s): {}", lines.join("; ")),
            why: "every run against that repository fails without it".into(),
            fix: "create the Secret in the named namespace (or enable credentialProjection)".into(),
        };
        return CheckResult::with_denials(check, outcome, Vec::new(), denied);
    }

    let unreadable: Vec<String> = rows
        .iter()
        .filter_map(|row| match &row.probe {
            SecretProbe::Unreadable(error) => Some(format!("{}: {error}", row.secret())),
            SecretProbe::Present | SecretProbe::Missing | SecretProbe::Denied => None,
        })
        .collect();
    if !unreadable.is_empty() {
        let outcome = Outcome::Warn(format!(
            "could not verify {} secret(s): {}",
            unreadable.len(),
            unreadable.join("; ")
        ));
        return CheckResult::with_denials(check, outcome, Vec::new(), denied);
    }

    let all_covered = denied_rows
        .iter()
        .all(|row| matches!(row.evidence, ConnectEvidence::Connected { .. }));
    if denied_rows.is_empty() {
        return CheckResult::with_denials(check, Outcome::Pass, Vec::new(), denied);
    }
    if !all_covered {
        // An uncovered denial: NotPermitted, naming the Secrets nothing vouches
        // for (a covered one beside them is not the reason).
        let uncovered: Vec<String> = denied_rows
            .iter()
            .filter(|row| matches!(row.evidence, ConnectEvidence::None))
            .map(|row| row.secret())
            .collect();
        let mut result = CheckResult::with_denials(check, Outcome::Pass, Vec::new(), denied);
        result.note = Some(match uncovered.as_slice() {
            [secret] => format!("Secret {secret} was not checked"),
            secrets => format!(
                "{} Secrets were not checked: {}",
                secrets.len(),
                join_capped(secrets, 5)
            ),
        });
        return result;
    }
    // The explicit exception: every Secret the caller could not read is one
    // the controller connected with.
    CheckResult {
        check,
        outcome: Outcome::Pass,
        objects: Vec::new(),
        denied: dedup_denials(denied),
        note: Some(covered_note(&denied_rows)),
    }
}

/// Read one credential Secret. Presence is all the check needs.
async fn probe_secret(ctx: &OpsCtx, namespace: &str, name: &str) -> SecretProbe {
    let api: Api<Secret> = Api::namespaced(ctx.client.clone(), namespace);
    match api.get_opt(name).await {
        Ok(Some(_)) => SecretProbe::Present,
        Ok(None) => SecretProbe::Missing,
        Err(e) if is_forbidden(&e) => SecretProbe::Denied,
        Err(e) => SecretProbe::Unreadable(short_kube_error(&e)),
    }
}

/// One credential Secret doctor will look for, before it has looked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialTarget {
    /// Where doctor looks ([`secret_namespace`]); `None` when the reference
    /// resolves to no namespace.
    pub namespace: Option<String>,
    /// The Secret's name.
    pub name: String,
    /// Which reference it is.
    pub role: SecretRole,
    /// What the repository's status proves about this Secret
    /// ([`secret_evidence`]).
    pub evidence: ConnectEvidence,
}

/// **Pure.** The credential Secrets `repo` references, each with the namespace
/// doctor looks in and what the controller's connect proves about it.
///
/// The password Secret is always the first reference
/// (`mover_creds_secret_refs`); a backend-auth Secret of the same name is the
/// same reference and does not appear twice.
pub fn credential_targets(
    repo: &RepoSummary,
    operator_namespace: Option<&str>,
) -> Vec<CredentialTarget> {
    let repository = connect_evidence(repo);
    let loaded_from = connect_namespace(repo, operator_namespace);
    mover_creds_secret_refs(&repo.backend, &repo.encryption, None)
        .into_iter()
        .enumerate()
        .map(|(idx, cred)| {
            let role = if idx == 0 {
                SecretRole::Password
            } else {
                SecretRole::BackendAuth
            };
            let namespace =
                secret_namespace(repo, role, cred.namespace.as_deref(), operator_namespace);
            let evidence =
                secret_evidence(repository, namespace.as_deref(), loaded_from.as_deref());
            CredentialTarget {
                namespace,
                name: cred.name,
                role,
                evidence,
            }
        })
        .collect()
}

/// The operator's namespace, for a `ClusterRepository` password reference that
/// names none: the caller's own knowledge when it has it (the console), else
/// the namespace of the controller Deployment, found by the chart's labels.
///
/// The lookup is made only when some reference needs it, and `None` when the
/// Deployment cannot be listed or found: the reference then resolves to no
/// namespace, as it always did.
async fn operator_namespace(
    ctx: &OpsCtx,
    known: Option<&str>,
    repos: &[RepoSummary],
) -> Option<String> {
    if let Some(ns) = known {
        return Some(ns.to_string());
    }
    let needed = repos.iter().any(|repo| {
        repo.kind == RepositoryKind::ClusterRepository
            && repo.encryption.password_secret_ref.namespace.is_none()
    });
    if !needed {
        return None;
    }
    let api: Api<Deployment> = Api::all(ctx.client.clone());
    let selector = "app.kubernetes.io/name=kopiur,app.kubernetes.io/component=controller";
    let listed = api
        .list(&ListParams::default().labels(selector))
        .await
        .ok()?;
    listed
        .items
        .first()
        .and_then(|d| d.metadata.namespace.clone())
}

async fn check_credentials(
    ctx: &OpsCtx,
    repos: &[RepoSummary],
    known_operator_namespace: Option<&str>,
) -> CheckResult {
    let operator_ns = operator_namespace(ctx, known_operator_namespace, repos).await;
    let mut rows = Vec::new();
    for repo in repos {
        for target in credential_targets(repo, operator_ns.as_deref()) {
            let probe = match target.namespace.as_deref() {
                Some(ns) => probe_secret(ctx, ns, &target.name).await,
                None => SecretProbe::Missing,
            };
            rows.push(CredentialRow {
                repository: repo.label(),
                namespace: target.namespace,
                name: target.name,
                probe,
                evidence: target.evidence,
            });
        }
    }
    credentials_outcome(&rows)
}

// --- SnapshotReplications ----------------------------------------------------

/// Find the [`RepoSummary`] a replication ref resolves to. An absent ref
/// namespace means "same as the CR" for a namespaced Repository. Pure.
fn find_replication_repo<'a>(
    repos: &'a [RepoSummary],
    rref: &kopiur_api::common::RepositoryRef,
    cr_namespace: &str,
) -> Option<&'a RepoSummary> {
    repos.iter().find(|s| {
        s.kind == rref.kind
            && s.name == rref.name
            && match rref.kind {
                RepositoryKind::ClusterRepository => true,
                RepositoryKind::Repository => {
                    s.namespace.as_deref()
                        == Some(rref.namespace.as_deref().unwrap_or(cr_namespace))
                }
            }
    })
}

/// Evaluate every listed `SnapshotReplication`. Pure, so the whole verdict
/// matrix is unit-testable from JSON fixtures.
///
/// - both refs must resolve to a listed repository AND that repository must be
///   `Ready` (a replication against a missing/unready repo cannot run) → Fail;
/// - `spec.suspend` → Warn (paused replication is a deliberate state, but a
///   forgotten one silently stops the off-site copy);
/// - phase `Failed` → Fail, surfacing the operator's own diagnosis (the
///   `Ready`/`Stalled` condition message the failed run's status body wrote);
/// - any `True` condition whose type names an identity Overlap (the runtime
///   backstop of the admission overlap check) → Warn with its message.
///
/// `repos` is `None` when the repository listing itself degraded — the ref
/// checks are skipped (warned about by the repositories check), the rest still
/// run. `all_namespaces` guards the resolve check: under a namespaced scope a
/// cross-namespace Repository ref is simply not listable, so "not found" there
/// proves nothing and is skipped rather than reported.
pub fn evaluate_snapshot_replications(
    items: &[kopiur_api::SnapshotReplication],
    repos: Option<&[RepoSummary]>,
    all_namespaces: bool,
) -> Outcome {
    snapshot_replications(items, repos, all_namespaces).0
}

/// [`evaluate_snapshot_replications`], with one [`ObjectFinding`] per problem
/// it names. Pure.
pub fn snapshot_replications(
    items: &[kopiur_api::SnapshotReplication],
    repos: Option<&[RepoSummary]>,
    all_namespaces: bool,
) -> (Outcome, Vec<ObjectFinding>) {
    use kopiur_api::SnapshotReplicationPhase;
    let mut fails: Vec<String> = Vec::new();
    let mut warns: Vec<String> = Vec::new();
    let mut objects: Vec<ObjectFinding> = Vec::new();
    for r in items {
        let ns = r.metadata.namespace.clone().unwrap_or_default();
        let label = format!("{ns}/{}", r.name_any());
        let target = FindingTarget::of(FindingKind::SnapshotReplication, &r.metadata);
        let mut fail = |line: String, message: String| {
            fails.push(line);
            objects.push(target.finding(FindingSeverity::Fail, message));
        };
        if let Some(repos) = repos {
            for (field, rref) in [
                ("sourceRef", &r.spec.source_ref),
                ("destinationRef", &r.spec.destination_ref),
            ] {
                let cross_ns_unlistable = !all_namespaces
                    && rref.kind == RepositoryKind::Repository
                    && rref.namespace.as_deref().is_some_and(|n| n != ns);
                if cross_ns_unlistable {
                    continue;
                }
                let ref_label = format!("{:?} {}", rref.kind, rref.name);
                let message = match find_replication_repo(repos, rref, &ns) {
                    None => Some(format!(
                        "{field} {ref_label} does not resolve to any listed repository"
                    )),
                    Some(repo) if repo.phase.as_deref() != Some("Ready") => Some(format!(
                        "{field} {ref_label} is not Ready ({}{})",
                        repo.phase.as_deref().unwrap_or("no status"),
                        repo.ready_message
                            .as_deref()
                            .map(|m| format!(": {m}"))
                            .unwrap_or_default()
                    )),
                    Some(_) => None,
                };
                if let Some(message) = message {
                    fail(format!("{label}: {message}"), message);
                }
            }
        }
        let conditions = r
            .status
            .as_ref()
            .map(|s| s.conditions.as_slice())
            .unwrap_or_default();
        // Exhaustive on purpose (phases ratchet): a future phase variant must
        // decide its doctor verdict here, not silently read as healthy.
        let failed = match r.status.as_ref().and_then(|s| s.phase.as_ref()) {
            Some(SnapshotReplicationPhase::Failed) => true,
            Some(
                SnapshotReplicationPhase::Pending
                | SnapshotReplicationPhase::Replicating
                | SnapshotReplicationPhase::Succeeded
                | SnapshotReplicationPhase::Suspended
                | SnapshotReplicationPhase::Unknown(_),
            )
            | None => false,
        };
        if failed {
            let message = format!(
                "last run Failed: {}",
                failure_message(conditions)
                    .unwrap_or_else(|| "(no condition message; kubectl describe it)".into())
            );
            fail(format!("{label} {message}"), message);
        }
        let mut warn = |line: String, message: String| {
            warns.push(line);
            objects.push(target.finding(FindingSeverity::Warn, message));
        };
        if r.spec.suspend {
            let message =
                "is suspended (spec.suspend: true); no replication runs until resumed".to_string();
            warn(format!("{label} {message}"), message);
        }
        // The runtime identity-overlap backstop: matched by type fragment so a
        // condition-name refinement operator-side surfaces here without a
        // plugin release (the same posture as the unregistered-gate report).
        for c in conditions {
            if c.status == "True" && c.type_.contains("Overlap") {
                let message = format!("{} — {}", c.type_, c.message);
                warn(format!("{label}: {message}"), message);
            }
        }
    }
    if !fails.is_empty() {
        fails.extend(warns);
        let outcome = Outcome::Fail {
            what: format!(
                "snapshot replications unhealthy: {}",
                join_capped(&fails, 5)
            ),
            why: "the replication cannot copy, so the off-site copy is going stale".into(),
            fix: "fix the named repository or ref; `kubectl describe snapshotreplication \
                  <name>` for events"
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

/// List `SnapshotReplication`s in scope and evaluate them. A 404 on the whole
/// resource (the CRD is newer than this cluster's operator) is a Pass — there
/// is nothing to check, and a brand-new check must not fail older installs.
///
/// `repo_denials` are the requests the repository listing was refused, when
/// that is why `repos` is `None`: the ref checks were skipped for them, so a
/// clean result is `NotPermitted` rather than a `Pass`.
async fn check_snapshot_replications(
    ctx: &OpsCtx,
    repos: Option<&[RepoSummary]>,
    repo_denials: Vec<Denial>,
) -> CheckResult {
    let check = DoctorCheck::SnapshotReplications;
    let api: Api<kopiur_api::SnapshotReplication> = match &ctx.scope {
        Scope::All => Api::all(ctx.client.clone()),
        Scope::Namespace(ns) => Api::namespaced(ctx.client.clone(), ns),
    };
    let items = match api.list(&ListParams::default()).await {
        Ok(l) => l.items,
        Err(kube::Error::Api(ae)) if ae.code == 404 => {
            return CheckResult::with_denials(check, Outcome::Pass, Vec::new(), repo_denials);
        }
        Err(e) => {
            let outcome = degraded_for(
                "list",
                "snapshotreplications",
                scope_namespace(&ctx.scope),
                &e,
            );
            return CheckResult::with_denials(check, outcome, Vec::new(), repo_denials);
        }
    };
    let (outcome, objects) = snapshot_replications(&items, repos, matches!(ctx.scope, Scope::All));
    CheckResult::with_denials(check, outcome, objects, repo_denials)
}

// --- the shared structural-gate core (pure) ---------------------------------

/// A live condition weighed against the shared registry.
#[derive(Debug)]
enum GateHit<'c> {
    /// The condition IS a registered gate: `type`, `status` AND `reason` match
    /// a row, so its severity and meaning are known.
    Known(&'static StructuralGate, &'c Condition),
    /// The condition's `type`+`status` is a gate polarity this build knows, but
    /// its `reason` matches no row — a gate a NEWER operator grew. Reported
    /// (naming the raw reason) rather than dropped: an unrecognized block is
    /// still a block, and the silence is the bug #359 was about.
    Unregistered(&'c Condition),
}

/// The most severe structural gate among `conditions` that applies to a kind,
/// per `covers` (one of the `GateScope::covers_*` classifiers).
///
/// Precedence, strictly: a registered `Fail` row, then a registered `Warn` row,
/// then an unregistered trip. Severity outranks position because
/// `status.conditions` is an arbitrarily-ordered array: without this, a
/// `RepositoryWritable=False` (Warn) listed before a `MoverPermitted=False`
/// (Fail) would silently downgrade the object's verdict — the same inversion
/// the unregistered-last ordering already guards against.
fn first_gate(conditions: &[Condition], covers: fn(GateScope) -> bool) -> Option<GateHit<'_>> {
    let mut warned: Option<GateHit<'_>> = None;
    let mut unregistered: Option<&Condition> = None;
    for cond in conditions {
        let scoped = || STRUCTURAL_GATES.iter().filter(|g| covers(g.applies_to));
        if let Some(gate) = scoped().find(|g| g.matches(&cond.type_, &cond.status, &cond.reason)) {
            match gate.severity {
                GateSeverity::Fail => return Some(GateHit::Known(gate, cond)),
                GateSeverity::Warn => warned.get_or_insert(GateHit::Known(gate, cond)),
            };
            continue;
        }
        if unregistered.is_none() && scoped().any(|g| g.trips(&cond.type_, &cond.status)) {
            unregistered = Some(cond);
        }
    }
    warned.or_else(|| unregistered.map(GateHit::Unregistered))
}

/// One line about a registered gate. The operator's condition message already
/// contains the exact fix command (`kubectl annotate namespace …`), so it is
/// quoted verbatim rather than paraphrased.
fn describe_gate(gate: &StructuralGate, cond: &Condition) -> String {
    format!(
        "blocked on {}={} ({}): {}",
        gate.condition, gate.blocked_status, gate.reason, cond.message
    )
}

/// One line about a gate whose `reason` this build has no row for.
fn describe_unregistered_gate(cond: &Condition) -> String {
    format!(
        "blocked on {}={} with unknown reason `{}` (the operator is newer than the \
         plugin): {}",
        cond.type_, cond.status, cond.reason, cond.message
    )
}

/// The phase facts the classifier needs, extracted per kind so one classifier
/// serves `Snapshot`, `Restore` and the phase-less `SnapshotSchedule`.
struct PhaseView<'a> {
    /// The phase string, for messages. `None` when the kind has no phase, or
    /// no status has been written yet.
    label: Option<&'a str>,
    /// Whether the operator considers the object finished
    /// (`SnapshotPhase::is_terminal` / `RestorePhase::is_terminal` — the single
    /// shared definition, so the CLI and the controller cannot disagree).
    terminal: bool,
    /// Whether the phase string is one this build cannot interpret.
    unknown: bool,
}

impl PhaseView<'_> {
    /// The view for a kind with no phase at all (`SnapshotSchedule`): never
    /// finished, never unreadable — only its gates matter.
    fn phaseless() -> Self {
        Self {
            label: None,
            terminal: false,
            unknown: false,
        }
    }
}

/// Why an object is worth surfacing. Ordered by how it is reported: gates
/// first (they never self-heal), then age, then version skew.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StuckKind {
    /// Parked on a registered structural gate. **Age-independent**: a gate is a
    /// permanent state, so waiting for `--stuck-threshold` before reporting it
    /// only delays the diagnosis (issue #359).
    Blocked {
        /// The registry row that identified it (its severity is the verdict).
        gate: &'static StructuralGate,
        /// The rendered [`describe_gate`] line — one renderer, so the CLI
        /// cannot describe the same gate two ways in two checks.
        detail: String,
        /// When the gate's condition tripped.
        since: Option<DateTime<Utc>>,
    },
    /// Non-terminal for longer than `--stuck-threshold`.
    Overdue,
    /// A phase string this plugin cannot interpret — the operator is newer.
    UnknownPhase {
        /// The raw phase string, verbatim.
        phase: String,
    },
    /// A gated condition tripped with a `reason` no registry row covers.
    UnregisteredGate {
        /// The full description (condition, raw reason, message).
        detail: String,
        /// When the gate's condition tripped.
        since: Option<DateTime<Utc>>,
    },
}

impl StuckKind {
    /// How loudly to report it. A registered gate defers to its row's severity;
    /// an overdue object or an unreadable phase is a Fail; an unknown reason
    /// warns, because this plugin cannot know that it blocks anything.
    fn severity(&self) -> GateSeverity {
        match self {
            Self::Blocked { gate, .. } => gate.severity,
            Self::Overdue | Self::UnknownPhase { .. } => GateSeverity::Fail,
            Self::UnregisteredGate { .. } => GateSeverity::Warn,
        }
    }

    /// Report order: blocked, then overdue, then version-skew.
    fn rank(&self) -> u8 {
        match self {
            Self::Blocked { .. } => 0,
            Self::Overdue => 1,
            Self::UnknownPhase { .. } => 2,
            Self::UnregisteredGate { .. } => 3,
        }
    }

    /// The clause appended after the object's name.
    fn detail(&self, threshold_label: &str) -> String {
        match self {
            Self::Blocked { detail, .. } => detail.clone(),
            Self::Overdue => format!("non-terminal for longer than {threshold_label}"),
            Self::UnknownPhase { phase } => {
                format!("phase `{phase}` is not one this plugin understands")
            }
            Self::UnregisteredGate { detail, .. } => detail.clone(),
        }
    }

    /// Why this class of finding matters (one sentence per class, deduped).
    fn why(&self) -> &'static str {
        match self {
            Self::Blocked { .. } => {
                "this block never self-heals; the object waits until someone acts"
            }
            Self::Overdue => {
                "a long Pending/Running usually means an unschedulable mover pod, a missing \
                 PVC, or an unreachable backend"
            }
            Self::UnknownPhase { .. } | Self::UnregisteredGate { .. } => {
                "this plugin does not know the phase/reason, so it cannot tell if the work \
                 is progressing"
            }
        }
    }

    /// How to fix this class of finding.
    fn fix(&self) -> &'static str {
        match self {
            Self::Blocked { .. } => {
                "run the command in the condition message above (the operator's own \
                 diagnosis); the object then continues on its own"
            }
            Self::Overdue => {
                "check `kubectl kopiur logs snapshot|restore <name>` and `kubectl describe`; \
                 for a legitimately long run, raise --stuck-threshold"
            }
            Self::UnknownPhase { .. } | Self::UnregisteredGate { .. } => UPGRADE_PLUGIN_FIX,
        }
    }

    /// When it went wrong: the gate's trip, when a gate holds it. Overdue and
    /// unreadable work has no such instant — only an age.
    fn since(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Blocked { since, .. } | Self::UnregisteredGate { since, .. } => *since,
            Self::Overdue | Self::UnknownPhase { .. } => None,
        }
    }
}

/// Classify one object. **Pure** — every IO-bound caller reduces to this.
///
/// Order is deliberate: an unreadable phase first (nothing else can be trusted
/// about the object), then a registered gate (age-independent), then the age
/// threshold, then an unregistered gate. Putting the unregistered gate LAST
/// keeps it from downgrading an object that is also overdue from Fail to Warn.
fn classify_stuck(
    phase: &PhaseView<'_>,
    conditions: &[Condition],
    covers: fn(GateScope) -> bool,
    age: Option<chrono::Duration>,
    threshold: chrono::Duration,
) -> Option<StuckKind> {
    if phase.unknown {
        return Some(StuckKind::UnknownPhase {
            phase: phase.label.unwrap_or("<unset>").to_string(),
        });
    }
    // Terminal work is finished: it is `RecentFailures`' business, not this
    // check's. A stale gate condition left on a completed object must not
    // resurrect it as "blocked".
    if phase.terminal {
        return None;
    }
    let gate = first_gate(conditions, covers);
    if let Some(GateHit::Known(gate, cond)) = gate {
        return Some(StuckKind::Blocked {
            gate,
            detail: describe_gate(gate, cond),
            since: transition_time(cond),
        });
    }
    if age.is_some_and(|a| a > threshold) {
        return Some(StuckKind::Overdue);
    }
    match gate {
        Some(GateHit::Unregistered(cond)) => Some(StuckKind::UnregisteredGate {
            detail: describe_unregistered_gate(cond),
            since: transition_time(cond),
        }),
        Some(GateHit::Known(..)) | None => None,
    }
}

/// How long an in-flight object has been waiting.
///
/// A `deletionTimestamp`, when present, is the anchor — NOT `creationTimestamp`.
/// A `Deleting` Snapshot is a finalizer reclaiming a kopia snapshot, and the
/// snapshots being reclaimed are the OLD ones: measuring a routine retention
/// prune of a 90-day-old Snapshot from its creation reports every prune wave as
/// stuck the instant it starts. Measured from the deletion request, only a
/// genuinely wedged finalizer trips the threshold.
fn stuck_age(meta: &kube::core::ObjectMeta, now: DateTime<Utc>) -> Option<chrono::Duration> {
    let t = meta
        .deletion_timestamp
        .as_ref()
        .or(meta.creation_timestamp.as_ref())?;
    let anchor = DateTime::from_timestamp(t.0.as_second(), 0)?;
    Some(now - anchor)
}

fn conditions_of(conditions: Option<&Vec<Condition>>) -> &[Condition] {
    conditions.map(Vec::as_slice).unwrap_or_default()
}

/// `classify_stuck` for a `Snapshot`. Pure.
fn snapshot_stuck(
    s: &Snapshot,
    now: DateTime<Utc>,
    threshold: chrono::Duration,
) -> Option<StuckKind> {
    let phase = s.status.as_ref().and_then(|st| st.phase.as_ref());
    let view = PhaseView {
        label: phase.map(PhaseLabel::label),
        terminal: phase.is_some_and(SnapshotPhase::is_terminal),
        unknown: phase.is_some_and(SnapshotPhase::is_unknown),
    };
    classify_stuck(
        &view,
        conditions_of(s.status.as_ref().map(|st| &st.conditions)),
        GateScope::covers_snapshot,
        stuck_age(&s.metadata, now),
        threshold,
    )
}

/// `classify_stuck` for a `Restore`. Pure.
fn restore_stuck(
    r: &Restore,
    now: DateTime<Utc>,
    threshold: chrono::Duration,
) -> Option<StuckKind> {
    let phase = r.status.as_ref().and_then(|st| st.phase.as_ref());
    let view = PhaseView {
        label: phase.map(PhaseLabel::label),
        terminal: phase.is_some_and(RestorePhase::is_terminal),
        unknown: phase.is_some_and(RestorePhase::is_unknown),
    };
    let conditions = conditions_of(r.status.as_ref().map(|st| &st.conditions));
    classify_stuck(
        &view,
        conditions,
        GateScope::covers_restore,
        repository_wait_age(conditions, now).or_else(|| stuck_age(&r.metadata, now)),
        threshold,
    )
}

/// How long a `Restore` has been waiting ON ITS REPOSITORY, when that is what
/// it is doing: held behind a repository that is not `Ready`, or waiting to
/// run again after its mover could not reach one. `None` otherwise. Pure.
///
/// Measured from when its `Ready` condition last changed, not from creation.
/// A populator `Restore` lives as long as the PVCs that name it, so by the time
/// an outage catches one it is usually months old; measured from creation it
/// would be reported as stuck "for longer than the threshold" the moment the
/// outage began, with advice about an unschedulable mover pod. A restore that
/// has been waiting on its repository for longer than the threshold is still
/// reported.
fn repository_wait_age(conditions: &[Condition], now: DateTime<Utc>) -> Option<chrono::Duration> {
    let ready = conditions
        .iter()
        .find(|c| c.type_ == kopiur_api::consts::READY_CONDITION)?;
    let waiting = ready.reason == kopiur_api::consts::REPOSITORY_NOT_READY_REASON
        || ready.reason == kopiur_api::consts::AWAITING_REPOSITORY_RETRY_REASON;
    if !waiting {
        return None;
    }
    Some(now - transition_time(ready)?)
}

/// `classify_stuck` for a `SnapshotSchedule` — gates only. Pure.
///
/// A schedule has no phase and no age to be overdue against; what it can have
/// is `ScheduleRunnable=False`, which under the default
/// `concurrencyPolicy: Forbid` means NO further backups will run while every
/// object involved still looks healthy — or `FanoutCapped=True`, a fired slot
/// SKIPPED because its members × repositories cross-product exceeded the
/// fan-out cap (and every future slot will keep skipping until the selector is
/// narrowed or the repository list shrunk).
fn schedule_stuck(s: &SnapshotSchedule) -> Option<StuckKind> {
    classify_stuck(
        &PhaseView::phaseless(),
        conditions_of(s.status.as_ref().map(|st| &st.conditions)),
        GateScope::covers_snapshot_schedule,
        None,
        chrono::Duration::zero(),
    )
}

/// `classify_stuck` for a `SnapshotPolicy` — gates only. Pure.
///
/// A policy is phase-less like a schedule; what it can carry is
/// `RepositoriesReady=False` (`GateScope::SnapshotPolicy`): part of a
/// multi-repository fan-out's fleet — or a single-repo policy's one repository
/// — is not `Ready`, so backups/retention/adoption/verification against the
/// not-ready subset are deferred while everything else looks healthy. The
/// registry row is Warn-severity (a deliberately-parked repository is a
/// plausible configuration), so it surfaces without failing the run on its own.
fn policy_stuck(p: &SnapshotPolicy) -> Option<StuckKind> {
    classify_stuck(
        &PhaseView::phaseless(),
        conditions_of(p.status.as_ref().map(|st| &st.conditions)),
        GateScope::covers_snapshot_policy,
        None,
        chrono::Duration::zero(),
    )
}

/// One classified object, ready to render.
struct StuckEntry {
    /// `snapshot media/nightly-1`.
    object: String,
    target: FindingTarget,
    kind: StuckKind,
}

/// Render the classified objects into a check outcome. Pure.
fn stuck_outcome(entries: &mut [StuckEntry], threshold_label: &str) -> Outcome {
    entries.sort_by_key(|e| e.kind.rank());
    let (failing, warning): (Vec<&StuckEntry>, Vec<&StuckEntry>) = entries
        .iter()
        .partition(|e| e.kind.severity() == GateSeverity::Fail);
    let line = |e: &&StuckEntry| format!("{}: {}", e.object, e.kind.detail(threshold_label));
    if !failing.is_empty() {
        // Only the failing findings drive why/fix; a warn-level finding cannot
        // add a clause to a report it did not cause.
        let clauses = |f: fn(&StuckKind) -> &'static str| {
            let mut out: Vec<&'static str> = failing.iter().map(|e| f(&e.kind)).collect();
            out.dedup();
            out.join(" — also: ")
        };
        let mut what: Vec<String> = failing.iter().map(line).collect();
        what.extend(warning.iter().map(line));
        return Outcome::Fail {
            what: what.join("; "),
            why: clauses(StuckKind::why),
            fix: clauses(StuckKind::fix),
        };
    }
    if warning.is_empty() {
        Outcome::Pass
    } else {
        Outcome::Warn(warning.iter().map(line).collect::<Vec<_>>().join("; "))
    }
}

/// The work objects both work-scoped checks read, listed once.
pub struct Work {
    /// Every `Snapshot` in scope.
    pub snapshots: Vec<Snapshot>,
    /// Every `Restore` in scope.
    pub restores: Vec<Restore>,
    /// Every `SnapshotSchedule` in scope.
    pub schedules: Vec<SnapshotSchedule>,
    /// Every `SnapshotPolicy` in scope.
    pub policies: Vec<SnapshotPolicy>,
    /// Kinds that could not be listed, as the outcome their error mapped to.
    ///
    /// Degradation is **per kind**, never all-or-nothing. A kubeconfig scoped
    /// to Snapshots and Restores but not SnapshotSchedules is ordinary, and
    /// discarding two successful listings because a third 403'd would report
    /// exit 0 with a blocked Snapshot sitting right there — the very failure
    /// mode #359 is about. What listed is still examined; what did not is named
    /// alongside the verdict.
    pub degraded: Vec<Outcome>,
}

/// Every work object in scope (Snapshots, Restores, schedules, policies), with
/// the kinds that could not be listed recorded in [`Work::degraded`] rather
/// than discarding the ones that succeeded.
pub async fn list_work(ctx: &OpsCtx) -> Work {
    async fn listed<K>(ctx: &OpsCtx, resource: &str, degraded: &mut Vec<Outcome>) -> Vec<K>
    where
        K: kube::Resource<Scope = kube::core::NamespaceResourceScope>
            + Clone
            + std::fmt::Debug
            + serde::de::DeserializeOwned,
        K::DynamicType: Default,
    {
        let api: Api<K> = match &ctx.scope {
            Scope::All => Api::all(ctx.client.clone()),
            Scope::Namespace(ns) => Api::namespaced(ctx.client.clone(), ns),
        };
        match api.list(&ListParams::default()).await {
            Ok(l) => l.items,
            Err(e) => {
                degraded.push(degraded_for(
                    "list",
                    resource,
                    scope_namespace(&ctx.scope),
                    &e,
                ));
                Vec::new()
            }
        }
    }
    let mut degraded = Vec::new();
    Work {
        snapshots: listed::<Snapshot>(ctx, "snapshots", &mut degraded).await,
        restores: listed::<Restore>(ctx, "restores", &mut degraded).await,
        schedules: listed::<SnapshotSchedule>(ctx, "snapshotschedules", &mut degraded).await,
        policies: listed::<SnapshotPolicy>(ctx, "snapshotpolicies", &mut degraded).await,
        degraded,
    }
}

/// The one-line summary of an outcome that has words. A refusal has none here:
/// it travels as a [`Denial`], never as text.
fn degradation_note(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Warn(msg) => Some(msg.clone()),
        Outcome::Fail { what, .. } => Some(what.clone()),
        Outcome::Pass | Outcome::NotPermitted(_) => None,
    }
}

/// `head` and `notes` as one sentence list, skipping whichever is empty.
fn with_notes(head: Option<String>, notes: &[String]) -> String {
    head.into_iter()
        .chain(notes.iter().cloned())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Fold per-kind listing degradations into a check's verdict, returning it
/// with the requests the listings were refused. Pure.
///
/// A finding always survives: a degradation with words is appended to a
/// `Fail`'s `what` rather than replacing it, so "a Snapshot is blocked AND
/// schedules were unreadable" reports both. A degradation that is itself fatal
/// (a decode/skew failure) escalates a Pass/Warn to `Fail`, because a kind
/// nobody could read is not a kind anybody verified.
///
/// A refused listing adds no words. It is returned as a [`Denial`] for
/// [`CheckResult::with_denials`], which turns an otherwise clean `Pass` into
/// `NotPermitted`.
pub fn merge_degradation(base: Outcome, degraded: &[Outcome]) -> (Outcome, Vec<Denial>) {
    let denied = dedup_denials(degraded.iter().flat_map(|o| match o {
        Outcome::NotPermitted(denials) => denials.clone(),
        Outcome::Pass | Outcome::Warn(_) | Outcome::Fail { .. } => Vec::new(),
    }));
    let notes: Vec<String> = degraded.iter().filter_map(degradation_note).collect();
    let fatal = degraded.iter().find_map(|o| match o {
        Outcome::Fail { why, fix, .. } => Some((why.clone(), fix.clone())),
        Outcome::Pass | Outcome::Warn(_) | Outcome::NotPermitted(_) => None,
    });
    let outcome = match (base, fatal) {
        (Outcome::Fail { what, why, fix }, _) => Outcome::Fail {
            what: with_notes(Some(what), &notes),
            why,
            fix,
        },
        (other, Some((why, fix))) => Outcome::Fail {
            what: with_notes(degradation_note(&other), &notes),
            why,
            fix,
        },
        (other, None) if notes.is_empty() => other,
        (other, None) => Outcome::Warn(with_notes(degradation_note(&other), &notes)),
    };
    (outcome, denied)
}

/// `ns/name`, with the namespace omitted for cluster-scoped objects.
fn object_label(kind: &str, meta: &kube::core::ObjectMeta) -> String {
    format!(
        "{kind} {}/{}",
        meta.namespace.clone().unwrap_or_default(),
        meta.name.clone().unwrap_or_default()
    )
}

/// Blocked or stuck work across `Snapshot`, `Restore`, `SnapshotSchedule` and
/// `SnapshotPolicy`.
pub fn check_stuck(work: &Work, threshold: std::time::Duration, now: DateTime<Utc>) -> Outcome {
    stuck(work, threshold, now).0
}

/// [`check_stuck`], with one [`ObjectFinding`] per blocked or stuck object.
/// Pure.
pub fn stuck(
    work: &Work,
    threshold: std::time::Duration,
    now: DateTime<Utc>,
) -> (Outcome, Vec<ObjectFinding>) {
    let threshold_label = format!("{}s", threshold.as_secs());
    let threshold = chrono::Duration::from_std(threshold).unwrap_or(chrono::Duration::hours(1));
    let mut entries = Vec::new();
    for s in &work.snapshots {
        if let Some(kind) = snapshot_stuck(s, now, threshold) {
            entries.push(StuckEntry {
                object: object_label("snapshot", &s.metadata),
                target: FindingTarget::of(FindingKind::Snapshot, &s.metadata),
                kind,
            });
        }
    }
    for r in &work.restores {
        if let Some(kind) = restore_stuck(r, now, threshold) {
            entries.push(StuckEntry {
                object: object_label("restore", &r.metadata),
                target: FindingTarget::of(FindingKind::Restore, &r.metadata),
                kind,
            });
        }
    }
    for s in &work.schedules {
        if let Some(kind) = schedule_stuck(s) {
            entries.push(StuckEntry {
                object: object_label("snapshotschedule", &s.metadata),
                target: FindingTarget::of(FindingKind::SnapshotSchedule, &s.metadata),
                kind,
            });
        }
    }
    for p in &work.policies {
        if let Some(kind) = policy_stuck(p) {
            entries.push(StuckEntry {
                object: object_label("snapshotpolicy", &p.metadata),
                target: FindingTarget::of(FindingKind::SnapshotPolicy, &p.metadata),
                kind,
            });
        }
    }
    let outcome = stuck_outcome(&mut entries, &threshold_label);
    let objects = entries
        .iter()
        .map(|e| {
            let mut finding = e
                .target
                .finding(e.kind.severity().into(), e.kind.detail(&threshold_label));
            finding.fix = Some(e.kind.fix().to_string());
            finding.at = e.kind.since();
            finding
        })
        .collect();
    (outcome, objects)
}

// --- recent failures --------------------------------------------------------

/// One terminally-`Failed` object.
struct FailureEntry {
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
fn keep_backup_fix(target: &FindingTarget) -> String {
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
fn failed_at(conditions: &[Condition], meta: &kube::core::ObjectMeta) -> Option<DateTime<Utc>> {
    failing_since(conditions).or_else(|| {
        meta.creation_timestamp
            .as_ref()
            .and_then(|t| DateTime::from_timestamp(t.0.as_second(), 0))
    })
}

/// The operator's failure diagnosis: the `Ready` condition message (which every
/// terminal write stamps), else the `Stalled` one.
fn failure_message(conditions: &[Condition]) -> Option<String> {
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

/// Join at most `cap` items, summarizing the rest.
fn join_capped(items: &[String], cap: usize) -> String {
    if items.len() <= cap {
        return items.join("; ");
    }
    format!("{}; (+{} more)", items[..cap].join("; "), items.len() - cap)
}

/// Terminal failures split by the `--failure-lookback` window. Pure.
///
/// The window exists because `failedJobsHistoryLimit` KEEPS Failed CRs by
/// design: an unbounded "any Failed object fails doctor" contract would leave
/// a healthy install permanently red because one backup failed last month.
/// Recent = a current problem (Fail); older = retained history (Warn).
fn failures_outcome(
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
fn retained_history_note(older: &[&&FailureEntry], lookback_label: &str) -> String {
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
fn failure_entry(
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
        Some(GateHit::Known(..) | GateHit::Unregistered(_)) | None => None,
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
fn check_recent_failures(
    work: &Work,
    lookback: std::time::Duration,
    now: DateTime<Utc>,
) -> Outcome {
    recent_failures(work, lookback, now).0
}

/// [`check_recent_failures`], with one [`ObjectFinding`] per failed object.
/// Pure.
fn recent_failures(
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
fn failure_findings(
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

async fn check_warnings(ctx: &OpsCtx, now: DateTime<Utc>) -> Outcome {
    let api: Api<Event> = match &ctx.scope {
        Scope::All => Api::all(ctx.client.clone()),
        Scope::Namespace(ns) => Api::namespaced(ctx.client.clone(), ns),
    };
    let listed = match api
        .list(&ListParams::default().fields("type=Warning"))
        .await
    {
        Ok(l) => l,
        Err(e) => {
            return degraded_for(
                "list",
                "events.events.k8s.io",
                scope_namespace(&ctx.scope),
                &e,
            );
        }
    };
    let recent = recent_warnings(&listed.items, now);
    if recent.is_empty() {
        Outcome::Pass
    } else {
        // Warnings are informational here — the specific checks above turn the
        // actionable ones into Fails; this is the catch-all surface.
        Outcome::Warn(warnings_note(&recent))
    }
}

/// When one Event last happened: the series' last observation, else the
/// event time, else (core/v1-emitted aggregated events) `lastTimestamp`, else
/// `creationTimestamp` — which is only the FIRST occurrence. **Pure.**
fn event_last_seen(e: &Event) -> Option<DateTime<Utc>> {
    let at = e
        .series
        .as_ref()
        .map(|s| s.last_observed_time.0)
        .or_else(|| e.event_time.as_ref().map(|t| t.0))
        .or_else(|| e.deprecated_last_timestamp.as_ref().map(|t| t.0))
        .or_else(|| e.metadata.creation_timestamp.as_ref().map(|t| t.0));
    at.and_then(|t| DateTime::from_timestamp(t.as_second(), 0))
}

/// The Warning Events on kopiur objects seen in the last hour, one line each,
/// deduplicated, **newest first** — a repeated warning by its latest
/// occurrence. [`warnings_note`] caps this list, so the order is what decides
/// which warnings a reader sees: it was alphabetical, and an older warning
/// whose reason sorted early could push the newest failure out of the cap.
/// **Pure.**
fn recent_warnings(events: &[Event], now: DateTime<Utc>) -> Vec<String> {
    let cutoff = now - chrono::Duration::hours(1);
    let mut latest: std::collections::BTreeMap<String, DateTime<Utc>> =
        std::collections::BTreeMap::new();
    for (line, at) in events
        .iter()
        .filter(|e| {
            e.regarding
                .as_ref()
                .and_then(|r| r.api_version.as_deref())
                .map(|v| v.starts_with(kopiur_api::GROUP))
                .unwrap_or(false)
        })
        .filter_map(|e| event_last_seen(e).filter(|t| *t > cutoff).map(|at| (e, at)))
        .map(|(e, at)| {
            let line = format!(
                "{} {}/{}: {}",
                e.reason.clone().unwrap_or_default(),
                e.regarding
                    .as_ref()
                    .and_then(|r| r.namespace.clone())
                    .unwrap_or_default(),
                e.regarding
                    .as_ref()
                    .and_then(|r| r.name.clone())
                    .unwrap_or_default(),
                e.note.clone().unwrap_or_default()
            );
            (line, at)
        })
    {
        let seen = latest.entry(line).or_insert(at);
        *seen = (*seen).max(at);
    }
    let mut recent: Vec<(String, DateTime<Utc>)> = latest.into_iter().collect();
    // Newest first; equal times fall back to the text, so the order is stable.
    recent
        .sort_by(|(a_line, a_at), (b_line, b_at)| b_at.cmp(a_at).then_with(|| a_line.cmp(b_line)));
    recent.into_iter().map(|(line, _)| line).collect()
}

/// The recent-warnings sentence, capped: the first five entries of the
/// newest-first list [`recent_warnings`] builds, in full, and a count of the rest, so a noisy hour cannot bury the report.
/// `kubectl get events --field-selector type=Warning -A` lists them all. **Pure.**
fn warnings_note(recent: &[String]) -> String {
    const SHOWN: usize = 5;
    let shown = recent
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(" | ");
    let rest = recent.len().saturating_sub(SHOWN);
    let more = if rest == 0 {
        String::new()
    } else {
        format!(
            " | (+{rest} more; `kubectl get events -A --field-selector type=Warning` lists them)"
        )
    };
    format!(
        "{} warning(s) on kopiur objects in the last hour: {shown}{more}",
        recent.len()
    )
}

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
    /// runs all ten, exactly as before this field existed.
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
}

/// The checks [`list_repos`] feeds. If none is asked for, the repository and
/// cluster-repository listings — and the Secret `get` per credential reference
/// that hangs off them — are skipped entirely.
pub const REPO_BACKED_CHECKS: [DoctorCheck; 3] = [
    DoctorCheck::RepositoriesReady,
    DoctorCheck::CredentialsPresent,
    DoctorCheck::SnapshotReplications,
];

/// The checks [`list_work`] feeds. If neither is asked for, the four work
/// listings are skipped entirely.
pub const WORK_BACKED_CHECKS: [DoctorCheck; 2] =
    [DoctorCheck::NoStuckWork, DoctorCheck::RecentFailures];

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
async fn run_repo_checks(ctx: &OpsCtx, params: &DoctorParams, out: &mut Vec<CheckResult>) {
    if !params.wants_any(&REPO_BACKED_CHECKS) {
        return;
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

/// The two work-scoped checks off one listing pass. A kind that could not be
/// listed degrades ONLY itself: whatever listed is still examined, and the
/// unreadable kind is named next to the verdict.
async fn run_work_checks(
    ctx: &OpsCtx,
    params: &DoctorParams,
    now: DateTime<Utc>,
    out: &mut Vec<CheckResult>,
) {
    if !params.wants_any(&WORK_BACKED_CHECKS) {
        return;
    }
    let work = list_work(ctx).await;
    out.extend(work_checks(&work, params, now));
}

/// **Pure.** The two work-scoped checks over an already-listed [`Work`], in
/// report order, for the ones `params` asks for.
///
/// Split out of the runner so a caller holding fixture objects gets exactly the
/// rows a live run would produce — the CLI/console parity ratchet feeds both
/// renderers from this (#695).
pub fn work_checks(work: &Work, params: &DoctorParams, now: DateTime<Utc>) -> Vec<CheckResult> {
    let mut out = Vec::new();
    if params.wants(DoctorCheck::NoStuckWork) {
        let (outcome, objects) = stuck(work, params.stuck_threshold, now);
        let (outcome, denied) = merge_degradation(outcome, &work.degraded);
        out.push(CheckResult::with_denials(
            DoctorCheck::NoStuckWork,
            outcome,
            objects,
            denied,
        ));
    }
    if params.wants(DoctorCheck::RecentFailures) {
        let (outcome, objects) = recent_failures(work, params.failure_lookback, now);
        let (outcome, denied) = merge_degradation(outcome, &work.degraded);
        out.push(CheckResult::with_denials(
            DoctorCheck::RecentFailures,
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
/// With [`DoctorParams::checks`] absent — the CLI's case — this runs all ten,
/// unchanged. With a subset, the checks outside it produce no row **and do no
/// work**: the shared listings each group depends on are skipped along with the
/// group. See [`DoctorParams::checks`] for why a caller would want that.
pub async fn run_all(ctx: &OpsCtx, params: &DoctorParams, now: DateTime<Utc>) -> DoctorReport {
    let mut checks = Vec::new();
    run_installation_checks(ctx, params, &mut checks).await;
    run_repo_checks(ctx, params, &mut checks).await;
    run_work_checks(ctx, params, now, &mut checks).await;
    // The Events list: one of the heaviest reads in a cluster, and the last
    // thing a caller after a specific failure needs.
    push_if_wanted!(
        checks,
        params,
        DoctorCheck::RecentWarnings,
        check_warnings(ctx, now)
    );
    DoctorReport { checks }
}

#[cfg(test)]
mod tests;
