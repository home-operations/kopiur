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
mod tests {
    use super::*;

    fn report(outcomes: Vec<Outcome>) -> DoctorReport {
        DoctorReport {
            checks: outcomes
                .into_iter()
                .map(|outcome| CheckResult::new(DoctorCheck::CrdsInstalled, outcome))
                .collect(),
        }
    }

    /// The stale-CRD-schema detector (#368 upgrade hazard): a live
    /// `snapshotpolicies` CRD from before `spec.repositories` must be flagged,
    /// because the apiserver would silently prune the field from applied
    /// objects; an up-to-date (or NEWER) live schema must pass.
    #[test]
    fn missing_spec_fields_flags_a_pruned_repositories_schema() {
        let expected = SnapshotPolicy::crd();

        // Up to date: live == expected ⇒ nothing missing.
        assert!(missing_spec_fields(&expected, &expected).is_empty());

        // Stale: strip `spec.repositories` from the live schema, the exact
        // shape a pre-multi-repo cluster serves after a helm-only upgrade.
        let mut live_json = serde_json::to_value(&expected).unwrap();
        let removed = live_json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]
            ["spec"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("repositories");
        assert!(removed.is_some(), "fixture must actually strip the field");
        let live: CustomResourceDefinition = serde_json::from_value(live_json).unwrap();
        assert_eq!(
            missing_spec_fields(&expected, &live),
            vec!["repositories".to_string()]
        );

        // Newer live schema (extra field) is NOT flagged — one direction only.
        let mut newer_json = serde_json::to_value(&expected).unwrap();
        newer_json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
            ["futureField"] = serde_json::json!({ "type": "string" });
        let newer: CustomResourceDefinition = serde_json::from_value(newer_json).unwrap();
        assert!(missing_spec_fields(&expected, &newer).is_empty());
    }

    /// A context pointed at a closed port. Nothing a selected check does can
    /// succeed against it, which is the point: the report still names exactly
    /// the checks that ran, and a check that made no request leaves no row.
    fn unreachable_ctx() -> OpsCtx {
        OpsCtx {
            client: kube::Client::try_from(kube::Config::new(
                "http://127.0.0.1:1/".parse().expect("a literal URL parses"),
            ))
            .expect("a Config with no auth builds a Client"),
            namespace: "kopiur-system".to_string(),
            scope: Scope::All,
            field_manager: "kopiur-test".to_string(),
        }
    }

    fn params_for(checks: Option<BTreeSet<DoctorCheck>>) -> DoctorParams {
        DoctorParams {
            stuck_threshold: std::time::Duration::from_secs(3600),
            failure_lookback: std::time::Duration::from_secs(86_400),
            operator_namespace: Some("kopiur-system".to_string()),
            checks,
        }
    }

    /// The selector's whole purpose is the work it AVOIDS, so the assertions
    /// are about the listings that must not happen.
    ///
    /// The overview's three failure-bearing checks need the repository listing
    /// and the work listing — but they must not drag along the three expensive
    /// reads the landing page was paying for on every visit: the `dryRun`
    /// create against the admission chain (`webhook-admits`), the Secret `get`
    /// per credential reference (`credentials-present`), and the cluster-wide
    /// Events list (`recent-warnings`).
    #[test]
    fn a_subset_skips_the_listings_its_unasked_for_checks_would_have_made() {
        let overview: BTreeSet<_> = [
            DoctorCheck::RepositoriesReady,
            DoctorCheck::NoStuckWork,
            DoctorCheck::RecentFailures,
        ]
        .into_iter()
        .collect();
        let params = params_for(Some(overview));

        for skipped in [
            DoctorCheck::CrdsInstalled,
            DoctorCheck::ControllerRunning,
            DoctorCheck::WebhookRunning,
            DoctorCheck::WebhookAdmits,
            DoctorCheck::CredentialsPresent,
            DoctorCheck::SnapshotReplications,
            DoctorCheck::RecentWarnings,
        ] {
            assert!(
                !params.wants(skipped),
                "{skipped:?} was not asked for and must not run"
            );
        }

        // Only checks the run needs may still make their shared listing.
        assert!(
            params.wants_any(&REPO_BACKED_CHECKS),
            "repositories-ready needs the repository listing"
        );
        assert!(
            params.wants_any(&WORK_BACKED_CHECKS),
            "the two work checks need the work listing"
        );

        // A selector of installation checks alone must skip BOTH shared
        // listings — the repository/cluster-repository lists with their Secret
        // fan-out, and the four work lists.
        let installation_only = params_for(Some(
            [DoctorCheck::CrdsInstalled, DoctorCheck::ControllerRunning]
                .into_iter()
                .collect(),
        ));
        assert!(
            !installation_only.wants_any(&REPO_BACKED_CHECKS),
            "no repository-backed check was asked for, so `list_repos` and the Secret \
             `get` per credential reference must never happen"
        );
        assert!(
            !installation_only.wants_any(&WORK_BACKED_CHECKS),
            "no work-backed check was asked for, so `list_work` must never happen"
        );
    }

    /// An absent selector is exactly today's behaviour: every check runs.
    #[test]
    fn an_absent_selector_runs_every_check() {
        let params = params_for(None);
        for check in DoctorCheck::ALL {
            assert!(params.wants(check), "{check:?} must run when none is named");
        }
        assert!(params.wants_any(&REPO_BACKED_CHECKS));
        assert!(params.wants_any(&WORK_BACKED_CHECKS));
    }

    /// End to end through `run_all`: the report names the checks that ran, and
    /// an unasked-for check leaves NO row. An absent row is "not run" — a
    /// consumer that read it as "passed" would call a cluster healthy on the
    /// strength of a check nobody performed.
    #[tokio::test]
    async fn run_all_reports_only_the_checks_it_was_asked_for() {
        let ctx = unreachable_ctx();
        let now = Utc::now();
        let asked: BTreeSet<_> = [DoctorCheck::NoStuckWork, DoctorCheck::RecentFailures]
            .into_iter()
            .collect();

        let report = run_all(&ctx, &params_for(Some(asked)), now).await;
        let ran: Vec<DoctorCheck> = report.checks.iter().map(|c| c.check).collect();
        assert_eq!(
            ran,
            vec![DoctorCheck::NoStuckWork, DoctorCheck::RecentFailures],
            "only the asked-for checks may produce rows, in report order"
        );
        for skipped in [
            DoctorCheck::WebhookAdmits,
            DoctorCheck::CredentialsPresent,
            DoctorCheck::RecentWarnings,
        ] {
            assert!(
                !ran.contains(&skipped),
                "{skipped:?} was not asked for, so it must not appear — not even as a Pass"
            );
        }
    }

    /// And the default still produces the full ten-row report against the same
    /// unreachable context, so the subset did not quietly become the norm.
    #[tokio::test]
    async fn run_all_without_a_selector_still_reports_every_check() {
        let report = run_all(&unreachable_ctx(), &params_for(None), Utc::now()).await;
        let ran: Vec<DoctorCheck> = report.checks.iter().map(|c| c.check).collect();
        assert_eq!(
            ran,
            DoctorCheck::ALL.to_vec(),
            "an absent selector must run every check, in run order"
        );
    }

    /// [`DoctorCheck::ALL`] is hand-written, so it is the one place a new check
    /// can be forgotten. The `position` match below is exhaustive: variant
    /// eleven does not compile until somebody writes its arm, and the arm is
    /// right next to the assertion telling them to extend `ALL` and the count.
    #[test]
    fn all_lists_every_check_once_in_run_order() {
        fn position(check: DoctorCheck) -> usize {
            match check {
                DoctorCheck::CrdsInstalled => 0,
                DoctorCheck::ControllerRunning => 1,
                DoctorCheck::WebhookRunning => 2,
                DoctorCheck::WebhookAdmits => 3,
                DoctorCheck::RepositoriesReady => 4,
                DoctorCheck::CredentialsPresent => 5,
                DoctorCheck::SnapshotReplications => 6,
                DoctorCheck::NoStuckWork => 7,
                DoctorCheck::RecentFailures => 8,
                DoctorCheck::RecentWarnings => 9,
            }
        }
        assert_eq!(
            DoctorCheck::ALL.len(),
            10,
            "a new check must be added to `DoctorCheck::ALL` (and to `position` above, \
             and to this count) or it can never be named in `?checks=`"
        );
        for (i, check) in DoctorCheck::ALL.iter().enumerate() {
            assert_eq!(
                position(*check),
                i,
                "`ALL` must list every check exactly once, in run order; {check:?} is at \
                 index {i}"
            );
        }
    }

    #[test]
    fn exit_code_is_one_iff_any_fail() {
        assert_eq!(report(vec![Outcome::Pass]).exit_code(), 0);
        assert_eq!(
            report(vec![Outcome::Pass, Outcome::Warn("x".into())]).exit_code(),
            0,
            "warnings must not fail the run"
        );
        assert_eq!(
            report(vec![
                Outcome::Pass,
                Outcome::Fail {
                    what: "w".into(),
                    why: "y".into(),
                    fix: "f".into()
                }
            ])
            .exit_code(),
            1
        );
        // Two values, never three. The wire doc on `DoctorReportView.exit_code`
        // claimed a `2` for failures and `1` for warnings, which described a
        // contract neither this function nor `kubectl kopiur doctor` has ever
        // had; a warning and a failure together are still exactly `1`.
        assert_eq!(
            report(vec![
                Outcome::Warn("x".into()),
                Outcome::Fail {
                    what: "w".into(),
                    why: "y".into(),
                    fix: "f".into()
                }
            ])
            .exit_code(),
            1,
            "a warning alongside a failure must not escalate the exit code past 1"
        );
    }

    /// A kube API error with `code`, as the apiserver sends it.
    fn api_error(code: u16, reason: &str, message: &str) -> kube::Error {
        kube::Error::Api(
            kube::core::Status::failure(message, reason)
                .with_code(code)
                .boxed(),
        )
    }

    /// The 403 from the issue, word for word.
    fn forbidden_error() -> kube::Error {
        api_error(
            403,
            "Forbidden",
            "secrets \"kopiur-ragnar-secret\" is forbidden: User \"kopiur-ui-anonymous\" cannot \
             get resource \"secrets\" in API group \"\" in the namespace \"kopiur-system\"",
        )
    }

    #[test]
    fn a_refused_request_is_not_permitted_with_the_grant_named() {
        let outcome = degraded_for("list", "secrets", Some("media"), &forbidden_error());
        let Outcome::NotPermitted(denied) = &outcome else {
            panic!("a 403 must be NotPermitted, got {outcome:?}");
        };
        assert_eq!(denied, &[Denial::new("list", "secrets", Some("media"))]);
        assert_eq!(outcome.severity(), Severity::NotPermitted);
        assert_eq!(
            denied[0].sentence(),
            "you may not list secrets in namespace media"
        );
        assert_eq!(
            denied[0].fix(),
            "grant `list` on `secrets` in namespace media to run this check"
        );
        // Cluster-wide: no namespace clause.
        let cluster = Denial::new("get", "customresourcedefinitions", None);
        assert_eq!(
            cluster.sentence(),
            "you may not get customresourcedefinitions"
        );
        assert_eq!(
            cluster.fix(),
            "grant `get` on `customresourcedefinitions` to run this check"
        );
    }

    /// A transport or server error is still a Warn, and its words are short:
    /// the `Status` struct never reaches a report (#798).
    #[test]
    fn an_unreadable_listing_warns_without_the_status_dump() {
        let e = api_error(500, "InternalError", "etcd timeout");
        let Outcome::Warn(msg) = degraded_for("list", "secrets", None, &e) else {
            panic!("a 500 must stay a Warn");
        };
        assert_eq!(msg, "cannot list secrets: 500 InternalError: etcd timeout");
        assert_eq!(
            short_kube_error(&forbidden_error()).split(':').next(),
            Some("403 Forbidden")
        );
        for text in [msg, short_kube_error(&forbidden_error())] {
            assert!(!text.contains("Status {"), "{text}");
        }
        // The shape being replaced really does dump the struct.
        assert!(format!("{}", forbidden_error()).contains("Status {"));
    }

    // --- the admission probe's classifier ------------------------------------

    #[test]
    fn the_admission_probe_classifier_reads_each_answer() {
        let ns = "kopiur-system";
        let denied_by_kopiur = api_error(
            403,
            "Forbidden",
            "admission webhook \"validate.kopiur.home-operations.com\" denied the request: bad ref",
        );
        assert!(matches!(
            classify_admission_probe(Err(&denied_by_kopiur), ns),
            Outcome::Pass
        ));

        let denied_by_other = api_error(
            403,
            "Forbidden",
            "admission webhook \"validate.kyverno.svc\" denied the request: policy",
        );
        let Outcome::Warn(msg) = classify_admission_probe(Err(&denied_by_other), ns) else {
            panic!("another webhook's denial must warn");
        };
        assert!(
            msg.contains("a non-kopiur webhook denied the probe"),
            "{msg}"
        );

        assert!(matches!(
            classify_admission_probe(Ok(()), ns),
            Outcome::Fail { .. }
        ));

        let unreachable = api_error(
            500,
            "InternalError",
            "failed calling webhook \"validate.kopiur.home-operations.com\": connection refused",
        );
        let Outcome::Fail { what, .. } = classify_admission_probe(Err(&unreachable), ns) else {
            panic!("an unreachable webhook must fail");
        };
        assert_eq!(what, "the API server cannot call the kopiur webhook");

        let other = api_error(503, "ServiceUnavailable", "try again");
        let Outcome::Warn(msg) = classify_admission_probe(Err(&other), ns) else {
            panic!("anything else is inconclusive");
        };
        assert_eq!(
            msg,
            "admission probe inconclusive: 503 ServiceUnavailable: try again"
        );
    }

    /// #798: a caller without `create` on snapshotpolicies is not permitted to
    /// run the probe. It is not a warning about the webhook.
    #[test]
    fn a_refused_admission_probe_is_not_permitted() {
        let refused = api_error(
            403,
            "Forbidden",
            "snapshotpolicies.kopiur.home-operations.com is forbidden: User \"alice\" cannot \
             create resource \"snapshotpolicies\"",
        );
        let outcome = classify_admission_probe(Err(&refused), "kopiur-system");
        let Outcome::NotPermitted(denied) = outcome else {
            panic!("a 403 that no webhook wrote must be NotPermitted, got {outcome:?}");
        };
        assert_eq!(
            denied,
            vec![Denial::new(
                "create",
                "snapshotpolicies",
                Some("kopiur-system")
            )]
        );
    }

    // --- Pass + denial ---------------------------------------------------------

    #[test]
    fn a_pass_with_any_denial_is_not_permitted_and_other_verdicts_keep_theirs() {
        let denial = Denial::new("list", "repositories", None);
        let check = DoctorCheck::SnapshotReplications;

        let clean = CheckResult::with_denials(check, Outcome::Pass, Vec::new(), Vec::new());
        assert!(matches!(clean.outcome, Outcome::Pass));
        assert!(clean.denied.is_empty());

        let pass = CheckResult::with_denials(
            check,
            Outcome::Pass,
            Vec::new(),
            vec![denial.clone(), denial.clone()],
        );
        assert_eq!(pass.outcome.severity(), Severity::NotPermitted);
        assert_eq!(pass.denied, vec![denial.clone()], "repeats are dropped");

        let warn = CheckResult::with_denials(
            check,
            Outcome::Warn("suspended".into()),
            Vec::new(),
            vec![denial.clone()],
        );
        assert_eq!(warn.outcome.severity(), Severity::Warn);
        assert_eq!(warn.denied, vec![denial.clone()]);

        let fail = CheckResult::with_denials(
            check,
            Outcome::Fail {
                what: "w".into(),
                why: "y".into(),
                fix: "f".into(),
            },
            Vec::new(),
            vec![denial.clone()],
        );
        assert_eq!(fail.outcome.severity(), Severity::Fail);
        assert_eq!(fail.denied, vec![denial.clone()]);

        // A NotPermitted outcome repeats its own list in `denied`.
        let own = CheckResult::new(check, Outcome::NotPermitted(vec![denial.clone()]));
        assert_eq!(own.denied, vec![denial]);
    }

    /// Only a `Fail` exits 1: a check the caller may not run does not.
    #[test]
    fn a_not_permitted_check_does_not_fail_the_run() {
        let denied = Outcome::NotPermitted(vec![Denial::new("get", "secrets", Some("media"))]);
        assert_eq!(report(vec![Outcome::Pass, denied]).exit_code(), 0);
    }

    // --- credentials-present ---------------------------------------------------

    fn ready_since() -> DateTime<Utc> {
        "2026-06-11T11:00:00Z".parse().expect("fixed instant")
    }

    fn covered() -> ConnectEvidence {
        ConnectEvidence::Connected {
            ready_since: Some(ready_since()),
        }
    }

    fn cred_row(name: &str, probe: SecretProbe, evidence: ConnectEvidence) -> CredentialRow {
        CredentialRow {
            repository: "Repository/nas".into(),
            namespace: Some("media".into()),
            name: name.into(),
            probe,
            evidence,
        }
    }

    fn secrets_denial() -> Denial {
        Denial::new("get", "secrets", Some("media"))
    }

    #[test]
    fn credentials_all_present_pass_with_nothing_to_add() {
        let result = credentials_outcome(&[
            cred_row("pw", SecretProbe::Present, ConnectEvidence::None),
            cred_row("s3", SecretProbe::Present, ConnectEvidence::None),
        ]);
        assert!(matches!(result.outcome, Outcome::Pass));
        assert!(result.denied.is_empty());
        assert_eq!(result.note, None);
    }

    /// The one exception to Pass + denial → NotPermitted: the caller could not
    /// read the Secret, the controller connected with it. Still a Pass, and it
    /// still says the read was denied.
    #[test]
    fn a_denied_secret_the_controller_connected_with_passes_and_says_so() {
        let result = credentials_outcome(&[cred_row("pw", SecretProbe::Denied, covered())]);
        assert!(matches!(result.outcome, Outcome::Pass), "{result:?}");
        assert_eq!(result.denied, vec![secrets_denial()]);
        assert_eq!(
            result.note.as_deref(),
            Some(
                "Secret media/pw is not readable by you; the controller connected with it \
                 (Repository/nas Ready since 2026-06-11T11:00:00+00:00)"
            )
        );

        // No dated Ready condition: the note makes no claim about when.
        let undated = credentials_outcome(&[cred_row(
            "pw",
            SecretProbe::Denied,
            ConnectEvidence::Connected { ready_since: None },
        )]);
        assert_eq!(
            undated.note.as_deref(),
            Some("Secret media/pw is not readable by you; the controller connected with it")
        );

        // Several: one sentence, one denial per namespace.
        let several = credentials_outcome(&[
            cred_row("pw", SecretProbe::Denied, covered()),
            cred_row("pw2", SecretProbe::Denied, covered()),
        ]);
        assert!(matches!(several.outcome, Outcome::Pass));
        assert_eq!(several.denied, vec![secrets_denial()]);
        assert_eq!(
            several.note.as_deref(),
            Some("2 Secrets are not readable by you; the controller connected with each")
        );
    }

    #[test]
    fn a_denied_secret_without_evidence_is_not_permitted() {
        // No evidence at all.
        let bare =
            credentials_outcome(&[cred_row("pw", SecretProbe::Denied, ConnectEvidence::None)]);
        assert_eq!(bare.outcome.severity(), Severity::NotPermitted);
        assert_eq!(bare.denied, vec![secrets_denial()]);
        assert_eq!(
            bare.note.as_deref(),
            Some("Secret media/pw was not checked")
        );

        // The password Secret is covered, the backend-auth Secret is not: one
        // unproven Secret is enough.
        let partial = credentials_outcome(&[
            cred_row("pw", SecretProbe::Denied, covered()),
            cred_row("s3", SecretProbe::Denied, ConnectEvidence::None),
        ]);
        assert_eq!(partial.outcome.severity(), Severity::NotPermitted);
        assert_eq!(
            partial.note.as_deref(),
            Some("Secret media/s3 was not checked"),
            "only the Secret nothing vouches for is named"
        );
    }

    #[test]
    fn a_missing_secret_fails_and_an_unreadable_one_warns_whatever_else_was_denied() {
        let missing = credentials_outcome(&[
            cred_row("pw", SecretProbe::Missing, ConnectEvidence::None),
            cred_row("s3", SecretProbe::Denied, covered()),
            cred_row(
                "x",
                SecretProbe::Unreadable("500 InternalError".into()),
                covered(),
            ),
        ]);
        let (what, ..) = fail_parts(&missing.outcome);
        assert_eq!(
            what,
            "missing credential Secret(s): Repository/nas: secret media/pw not found"
        );
        assert_eq!(
            missing.denied,
            vec![secrets_denial()],
            "a Fail keeps the denial"
        );

        let mut no_namespace = cred_row("pw", SecretProbe::Missing, ConnectEvidence::None);
        no_namespace.repository = "ClusterRepository/shared".into();
        no_namespace.namespace = None;
        let (what, ..) = fail_parts(&credentials_outcome(&[no_namespace]).outcome);
        assert_eq!(
            what,
            "missing credential Secret(s): ClusterRepository/shared: secret \"pw\" has no \
             namespace (set one on the ClusterRepository's reference)"
        );

        let unreadable = credentials_outcome(&[
            cred_row(
                "pw",
                SecretProbe::Unreadable("500 InternalError".into()),
                covered(),
            ),
            cred_row("s3", SecretProbe::Denied, covered()),
        ]);
        let Outcome::Warn(msg) = &unreadable.outcome else {
            panic!("an unreadable Secret must warn, got {unreadable:?}");
        };
        assert_eq!(
            msg,
            "could not verify 1 secret(s): media/pw: 500 InternalError"
        );
        assert_eq!(
            unreadable.denied,
            vec![secrets_denial()],
            "a Warn keeps the denial"
        );
        assert_eq!(unreadable.note, None);
    }

    /// A `Repository` as the controller leaves it, with the connect record
    /// under test.
    fn repo_connected(status: serde_json::Value, generation: i64, suspend: bool) -> RepoSummary {
        let repo: Repository = serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Repository",
            "metadata": { "name": "nas", "namespace": "media", "generation": generation },
            "spec": {
                "backend": { "filesystem": { "path": "/repo" } },
                "encryption": { "passwordSecretRef": { "name": "creds", "key": "KOPIA_PASSWORD" } },
                "suspend": suspend
            },
            "status": status,
        }))
        .expect("repository fixture");
        summarize_repository(&repo)
    }

    fn ready_status() -> serde_json::Value {
        serde_json::json!({
            "phase": "Ready",
            "observedGeneration": 3,
            "resolvedCredentialVersion": "8841",
            "conditions": [{
                "type": "Ready", "status": "True", "reason": "Ready", "message": "connected",
                "lastTransitionTime": "2026-06-11T11:00:00Z"
            }],
        })
    }

    #[test]
    fn connect_evidence_needs_ready_the_current_generation_and_a_recorded_credential() {
        assert_eq!(
            connect_evidence(&repo_connected(ready_status(), 3, false)),
            covered()
        );

        // Each condition, removed on its own, removes the evidence.
        let mut not_ready = ready_status();
        not_ready["phase"] = "Degraded".into();
        let mut stale = ready_status();
        stale["observedGeneration"] = 2.into();
        let mut never_connected = ready_status();
        never_connected
            .as_object_mut()
            .unwrap()
            .remove("resolvedCredentialVersion");
        let mut unobserved = ready_status();
        unobserved
            .as_object_mut()
            .unwrap()
            .remove("observedGeneration");
        for (why, status) in [
            ("not Ready", not_ready),
            ("spec changed since", stale),
            ("no credential version recorded", never_connected),
            ("no observedGeneration", unobserved),
            ("no status", serde_json::json!({})),
        ] {
            assert_eq!(
                connect_evidence(&repo_connected(status, 3, false)),
                ConnectEvidence::None,
                "{why}"
            );
        }
        // A suspended repository stamps observedGeneration without connecting.
        assert_eq!(
            connect_evidence(&repo_connected(ready_status(), 3, true)),
            ConnectEvidence::None
        );

        // An undated or False Ready condition gives evidence with no time.
        let mut undated = ready_status();
        undated["conditions"] = serde_json::json!([]);
        assert_eq!(
            connect_evidence(&repo_connected(undated, 3, false)),
            ConnectEvidence::Connected { ready_since: None }
        );
    }

    #[test]
    fn expected_crds_covers_all_nine_kinds() {
        let names: Vec<String> = expected_crds().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names.len(), 9);
        assert!(
            names.contains(&"snapshotreplications.kopiur.home-operations.com".to_string()),
            "{names:?}"
        );
        for n in &names {
            assert!(n.ends_with(".kopiur.home-operations.com"), "{n}");
        }
    }

    #[test]
    fn an_undecodable_list_fails_instead_of_degrading_to_warn() {
        // Version skew: the whole kind vanished from every check that follows,
        // so "could not verify" + exit 0 would be a green report about a
        // cluster this plugin cannot read.
        let e = kube::Error::SerdeError(
            serde_json::from_str::<SnapshotPhase>("not-json").expect_err("decode error"),
        );
        let Outcome::Fail { what, fix, .. } = degraded_for("list", "snapshots", None, &e) else {
            panic!("a decode failure must be a Fail");
        };
        assert!(what.contains("cannot decode the snapshots"), "{what}");
        assert!(fix.contains("upgrade the plugin"), "{fix}");
    }

    // --- fixtures ------------------------------------------------------------

    const NOW: &str = "2026-06-11T12:00:00Z";

    fn now() -> DateTime<Utc> {
        NOW.parse().expect("fixed clock")
    }

    fn ago(minutes: i64) -> String {
        (now() - chrono::Duration::minutes(minutes)).to_rfc3339()
    }

    fn hour() -> chrono::Duration {
        chrono::Duration::hours(1)
    }

    /// A condition as the operator writes it (JSON, so the decode path is the
    /// cluster's).
    fn condition(type_: &str, status: &str, reason: &str, message: &str) -> serde_json::Value {
        serde_json::json!({
            "type": type_,
            "status": status,
            "reason": reason,
            "message": message,
            "lastTransitionTime": ago(5),
        })
    }

    fn snapshot(meta: serde_json::Value, status: serde_json::Value) -> Snapshot {
        serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Snapshot",
            "metadata": meta,
            "spec": {},
            "status": status,
        }))
        .expect("snapshot fixture")
    }

    /// A Snapshot created `age_minutes` ago, at `phase`, with `conditions`.
    fn snap_at(phase: &str, age_minutes: i64, conditions: Vec<serde_json::Value>) -> Snapshot {
        snapshot(
            serde_json::json!({
                "name": "nightly-1",
                "namespace": "media",
                "creationTimestamp": ago(age_minutes),
            }),
            serde_json::json!({ "phase": phase, "conditions": conditions }),
        )
    }

    /// #813: an old populator `Restore` caught by an outage is not "stuck for
    /// months". Its wait is measured from when it began; a wait that itself
    /// outlasts the threshold is still reported.
    #[test]
    fn a_restore_waiting_on_its_repository_is_aged_from_when_the_wait_began() {
        let waiting = |reason: &str, since_minutes: i64| {
            let mut ready = condition("Ready", "False", reason, "waiting");
            ready["lastTransitionTime"] = ago(since_minutes).into();
            // Created 90 days ago: a restore-on-create populator kept in Git.
            restore_at("Pending", 90 * 24 * 60, vec![ready])
        };
        for reason in ["RepositoryNotReady", "AwaitingRepositoryRetry"] {
            assert_eq!(
                restore_stuck(&waiting(reason, 5), now(), hour()),
                None,
                "{reason}: five minutes into an outage is not stuck"
            );
            assert_eq!(
                restore_stuck(&waiting(reason, 120), now(), hour()),
                Some(StuckKind::Overdue),
                "{reason}: two hours of waiting is worth reporting"
            );
        }
        // Any other Pending restore is aged from creation, as before.
        assert_eq!(
            restore_stuck(&waiting("WaitingForSnapshot", 5), now(), hour()),
            Some(StuckKind::Overdue)
        );
    }

    fn restore_at(phase: &str, age_minutes: i64, conditions: Vec<serde_json::Value>) -> Restore {
        serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Restore",
            "metadata": {
                "name": "r1",
                "namespace": "media",
                "creationTimestamp": ago(age_minutes),
            },
            "spec": {
                "source": { "snapshotRef": { "name": "nightly-1" } },
                "target": { "pvcRef": { "name": "data" } }
            },
            "status": { "phase": phase, "conditions": conditions },
        }))
        .expect("restore fixture")
    }

    fn schedule_with(conditions: Vec<serde_json::Value>) -> SnapshotSchedule {
        serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "SnapshotSchedule",
            "metadata": { "name": "nightly", "namespace": "media" },
            "spec": { "policyRef": { "name": "nightly" }, "schedule": { "cron": "0 2 * * *" } },
            "status": { "conditions": conditions },
        }))
        .expect("schedule fixture")
    }

    fn repo_with(phase: &str, conditions: Vec<serde_json::Value>) -> RepoSummary {
        let repo: Repository = serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Repository",
            "metadata": { "name": "nas", "namespace": "media" },
            "spec": {
                "backend": { "filesystem": { "path": "/repo" } },
                "encryption": { "passwordSecretRef": { "name": "creds", "key": "KOPIA_PASSWORD" } }
            },
            "status": { "phase": phase, "conditions": conditions },
        }))
        .expect("repository fixture");
        summarize_repository(&repo)
    }

    // --- SnapshotReplications check ------------------------------------------

    fn named_repo(name: &str, namespace: &str, phase: &str, ready_message: &str) -> RepoSummary {
        let conditions = if ready_message.is_empty() {
            vec![]
        } else {
            vec![condition(
                "Ready",
                "False",
                "BackendUnreachable",
                ready_message,
            )]
        };
        let repo: Repository = serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Repository",
            "metadata": { "name": name, "namespace": namespace },
            "spec": {
                "backend": { "filesystem": { "path": "/repo" } },
                "encryption": { "passwordSecretRef": { "name": "creds" } }
            },
            "status": { "phase": phase, "conditions": conditions },
        }))
        .expect("repository fixture");
        summarize_repository(&repo)
    }

    fn replication(
        spec_extra: serde_json::Value,
        status: serde_json::Value,
    ) -> kopiur_api::SnapshotReplication {
        let mut spec = serde_json::json!({
            "sourceRef": { "kind": "Repository", "name": "src" },
            "destinationRef": { "kind": "Repository", "name": "dst" },
            "schedule": { "cron": "0 6 * * *" },
        });
        if let (Some(base), Some(extra)) = (spec.as_object_mut(), spec_extra.as_object()) {
            for (k, v) in extra {
                base.insert(k.clone(), v.clone());
            }
        }
        serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "SnapshotReplication",
            "metadata": { "name": "to-offsite", "namespace": "media" },
            "spec": spec,
            "status": status,
        }))
        .expect("replication fixture")
    }

    fn healthy_repl_repos() -> Vec<RepoSummary> {
        vec![
            named_repo("src", "media", "Ready", ""),
            named_repo("dst", "media", "Ready", ""),
        ]
    }

    #[test]
    fn healthy_snapshot_replication_passes() {
        let items = [replication(
            serde_json::json!({}),
            serde_json::json!({ "phase": "Succeeded" }),
        )];
        let outcome = evaluate_snapshot_replications(&items, Some(&healthy_repl_repos()), false);
        assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
    }

    #[test]
    fn unresolvable_destination_ref_fails_naming_the_ref() {
        let repos = vec![named_repo("src", "media", "Ready", "")];
        let items = [replication(serde_json::json!({}), serde_json::json!({}))];
        let (what, why, _) =
            fail_parts(&evaluate_snapshot_replications(&items, Some(&repos), false));
        assert!(
            what.contains("media/to-offsite: destinationRef Repository dst does not resolve"),
            "{what}"
        );
        assert!(why.contains("cannot copy"), "{why}");
    }

    #[test]
    fn unready_source_repo_fails_with_the_ready_message() {
        let repos = vec![
            named_repo(
                "src",
                "media",
                "Failed",
                "credentials rejected; fix the Secret",
            ),
            named_repo("dst", "media", "Ready", ""),
        ];
        let items = [replication(serde_json::json!({}), serde_json::json!({}))];
        let (what, _, _) = fail_parts(&evaluate_snapshot_replications(&items, Some(&repos), false));
        assert!(
            what.contains("sourceRef Repository src is not Ready (Failed: credentials rejected"),
            "{what}"
        );
    }

    #[test]
    fn suspended_replication_warns() {
        let items = [replication(
            serde_json::json!({ "suspend": true }),
            serde_json::json!({}),
        )];
        let outcome = evaluate_snapshot_replications(&items, Some(&healthy_repl_repos()), false);
        let Outcome::Warn(msg) = outcome else {
            panic!("suspend must warn, got {outcome:?}");
        };
        assert!(msg.contains("media/to-offsite is suspended"), "{msg}");
    }

    #[test]
    fn failed_replication_surfaces_the_condition_message() {
        let items = [replication(
            serde_json::json!({}),
            serde_json::json!({
                "phase": "Failed",
                "conditions": [condition(
                    "Ready",
                    "False",
                    "ReplicationFailed",
                    "kopia snapshot migrate exited 1: destination repository not initialized",
                )],
            }),
        )];
        let (what, _, fix) = fail_parts(&evaluate_snapshot_replications(
            &items,
            Some(&healthy_repl_repos()),
            false,
        ));
        assert!(
            what.contains("media/to-offsite last run Failed: kopia snapshot migrate exited 1"),
            "{what}"
        );
        assert!(
            fix.contains("kubectl describe snapshotreplication"),
            "{fix}"
        );
    }

    #[test]
    fn overlap_condition_is_surfaced_as_a_warning() {
        let items = [replication(
            serde_json::json!({}),
            serde_json::json!({
                "phase": "Succeeded",
                "conditions": [condition(
                    "IdentityOverlap",
                    "True",
                    "DestinationPolicyOverlap",
                    "selection overlaps pg@billing:/pvc/data written by SnapshotPolicy media/pg",
                )],
            }),
        )];
        let outcome = evaluate_snapshot_replications(&items, Some(&healthy_repl_repos()), false);
        let Outcome::Warn(msg) = outcome else {
            panic!("an overlap condition must warn, got {outcome:?}");
        };
        assert!(msg.contains("IdentityOverlap"), "{msg}");
        assert!(msg.contains("pg@billing:/pvc/data"), "{msg}");
    }

    #[test]
    fn missing_repo_listing_skips_ref_checks_but_keeps_the_rest() {
        // Repos unlistable (not permitted): the resolve arm is skipped — no false Fail —
        // while a suspended replication still warns.
        let items = [replication(
            serde_json::json!({ "suspend": true }),
            serde_json::json!({}),
        )];
        let outcome = evaluate_snapshot_replications(&items, None, false);
        assert!(matches!(outcome, Outcome::Warn(_)), "{outcome:?}");
    }

    #[test]
    fn cross_namespace_ref_is_not_reported_missing_under_a_namespaced_scope() {
        // Under `-n media`, a sourceRef pinned to another namespace is simply
        // not listable — "not found" proves nothing there and must not Fail.
        let items = [replication(
            serde_json::json!({
                "sourceRef": { "kind": "Repository", "name": "src", "namespace": "backups" },
            }),
            serde_json::json!({}),
        )];
        let repos = vec![named_repo("dst", "media", "Ready", "")];
        let outcome = evaluate_snapshot_replications(&items, Some(&repos), false);
        assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
        // Under -A the same miss IS conclusive.
        let outcome = evaluate_snapshot_replications(&items, Some(&repos), true);
        assert!(matches!(outcome, Outcome::Fail { .. }), "{outcome:?}");
    }

    /// The privileged-mover refusal, verbatim in shape: the operator's message
    /// carries the fix command, which doctor must quote.
    fn mover_blocked_condition() -> serde_json::Value {
        condition(
            kopiur_api::consts::MOVER_PERMITTED_CONDITION,
            "False",
            kopiur_api::consts::PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
            "the mover needs elevated privileges; run: kubectl annotate namespace media \
             kopiur.home-operations.com/privileged-movers=true",
        )
    }

    fn work(snapshots: Vec<Snapshot>, restores: Vec<Restore>) -> Work {
        Work {
            snapshots,
            restores,
            schedules: Vec::new(),
            policies: Vec::new(),
            degraded: Vec::new(),
        }
    }

    fn fail_parts(outcome: &Outcome) -> (String, String, String) {
        match outcome {
            Outcome::Fail { what, why, fix } => (what.clone(), why.clone(), fix.clone()),
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    // --- the #359 regressions -----------------------------------------------

    #[test]
    fn blocked_snapshot_fails_immediately_under_threshold() {
        // THE issue: a Snapshot parked on `MoverPermitted=False` one minute ago.
        // The pre-fix check looked only at phase + a 1h age, so this reported
        // all-green for an hour — of an outage that never self-heals.
        let w = work(
            vec![snap_at("Pending", 1, vec![mover_blocked_condition()])],
            vec![],
        );
        let outcome = check_stuck(&w, std::time::Duration::from_secs(3600), now());
        let (what, why, fix) = fail_parts(&outcome);
        assert!(what.contains("snapshot media/nightly-1"), "{what}");
        assert!(what.contains("MoverPermitted=False"), "{what}");
        assert!(
            what.contains("PrivilegedMoverNotPermitted"),
            "the registry reason must be named: {what}"
        );
        assert!(
            what.contains("kubectl annotate namespace media"),
            "the operator's fix command must be quoted verbatim: {what}"
        );
        assert!(why.contains("never self-heals"), "{why}");
        assert!(fix.contains("operator's own diagnosis"), "{fix}");
    }

    #[test]
    fn a_blocked_object_is_dated_by_when_its_gate_tripped() {
        let w = work(
            vec![snap_at("Pending", 1, vec![mover_blocked_condition()])],
            vec![],
        );
        let (_, objects) = stuck(&w, std::time::Duration::from_secs(3600), now());
        assert_eq!(objects.len(), 1);
        let tripped: DateTime<Utc> = ago(5).parse().unwrap();
        assert_eq!(objects[0].at, Some(tripped));
    }

    #[test]
    fn blocked_restore_mirrors_the_snapshot_gate() {
        let w = work(
            vec![],
            vec![restore_at("Pending", 1, vec![mover_blocked_condition()])],
        );
        let (what, ..) = fail_parts(&check_stuck(
            &w,
            std::time::Duration::from_secs(3600),
            now(),
        ));
        assert!(what.contains("restore media/r1"), "{what}");
        assert!(what.contains("MoverPermitted=False"), "{what}");
    }

    #[test]
    fn deleting_past_threshold_measured_from_deletion_timestamp() {
        // A wedged finalizer: deleted 3h ago, still Deleting, no gate condition.
        // The clock runs from the DELETION request.
        let s = snapshot(
            serde_json::json!({
                "name": "nightly-1",
                "namespace": "media",
                "creationTimestamp": ago(60 * 24 * 90),
                "deletionTimestamp": ago(180),
            }),
            serde_json::json!({ "phase": "Deleting" }),
        );
        let (what, ..) = fail_parts(&check_stuck(
            &work(vec![s], vec![]),
            std::time::Duration::from_secs(3600),
            now(),
        ));
        assert!(what.contains("non-terminal for longer than"), "{what}");
    }

    #[test]
    fn routine_prune_of_old_snapshot_is_not_stuck() {
        // The false-positive the deletionTimestamp anchor exists to prevent: a
        // 90-day-old Snapshot deleted 60 seconds ago by a retention prune. Its
        // CREATION age is enormous; its deletion is seconds old.
        let s = snapshot(
            serde_json::json!({
                "name": "nightly-1",
                "namespace": "media",
                "creationTimestamp": ago(60 * 24 * 90),
                "deletionTimestamp": ago(1),
            }),
            serde_json::json!({ "phase": "Deleting" }),
        );
        assert!(matches!(
            check_stuck(
                &work(vec![s], vec![]),
                std::time::Duration::from_secs(3600),
                now()
            ),
            Outcome::Pass
        ));
    }

    #[test]
    fn deletion_held_snapshot_is_blocked_not_overdue() {
        // The mass-deletion breaker holds the finalizer: age-independent, and
        // reported as the GATE (which names the ack command), not as "old".
        let s = snapshot(
            serde_json::json!({
                "name": "nightly-1",
                "namespace": "media",
                "creationTimestamp": ago(60 * 24 * 90),
                "deletionTimestamp": ago(1),
            }),
            serde_json::json!({
                "phase": "Deleting",
                "conditions": [condition(
                    kopiur_api::consts::DELETION_HELD_CONDITION,
                    "True",
                    kopiur_api::consts::MASS_DELETION_BREAKER_REASON,
                    "held pending acknowledgement; run: kubectl annotate repository nas …",
                )],
            }),
        );
        let (what, ..) = fail_parts(&check_stuck(
            &work(vec![s], vec![]),
            std::time::Duration::from_secs(3600),
            now(),
        ));
        assert!(what.contains("DeletionHeld=True"), "{what}");
        assert!(
            !what.contains("non-terminal for longer than"),
            "a held deletion is blocked, not overdue: {what}"
        );
    }

    #[test]
    fn terminal_phases_are_never_stuck() {
        // Every terminal phase, even ancient, even carrying a stale gate
        // condition: finished work is `RecentFailures`' business.
        for phase in SnapshotPhase::ALL.iter().filter(|p| p.is_terminal()) {
            let s = snap_at(phase.label(), 60 * 24 * 30, vec![mover_blocked_condition()]);
            assert_eq!(
                snapshot_stuck(&s, now(), hour()),
                None,
                "terminal SnapshotPhase::{phase:?} must never be stuck"
            );
        }
        for phase in RestorePhase::ALL.iter().filter(|p| p.is_terminal()) {
            let r = restore_at(phase.label(), 60 * 24 * 30, vec![mover_blocked_condition()]);
            assert_eq!(
                restore_stuck(&r, now(), hour()),
                None,
                "terminal RestorePhase::{phase:?} must never be stuck"
            );
        }
        // …and every non-terminal one IS reported once it is old enough, so
        // this test cannot pass by classifying everything as finished.
        for phase in SnapshotPhase::ALL.iter().filter(|p| !p.is_terminal()) {
            let s = snap_at(phase.label(), 180, vec![]);
            assert_eq!(
                snapshot_stuck(&s, now(), hour()),
                Some(StuckKind::Overdue),
                "in-flight SnapshotPhase::{phase:?} past the threshold must be Overdue"
            );
        }
    }

    #[test]
    fn unknown_phase_fails_with_upgrade_hint() {
        // A phase written by a NEWER operator. It decodes (M2's `Unknown`
        // fallback) instead of poisoning the list, and doctor says so.
        let s = snap_at("Quiescing", 1, vec![]);
        let (what, _, fix) = fail_parts(&check_stuck(
            &work(vec![s], vec![]),
            std::time::Duration::from_secs(3600),
            now(),
        ));
        assert!(what.contains("`Quiescing`"), "{what}");
        assert!(fix.contains("upgrade the plugin"), "{fix}");
    }

    #[test]
    fn fresh_pending_work_is_not_stuck() {
        let w = work(
            vec![snap_at("Pending", 1, vec![])],
            vec![restore_at("Restoring", 1, vec![])],
        );
        assert!(matches!(
            check_stuck(&w, std::time::Duration::from_secs(3600), now()),
            Outcome::Pass
        ));
    }

    #[test]
    fn pending_past_threshold_is_overdue() {
        let w = work(vec![snap_at("Pending", 180, vec![])], vec![]);
        let (what, why, fix) = fail_parts(&check_stuck(
            &w,
            std::time::Duration::from_secs(3600),
            now(),
        ));
        assert!(
            what.contains("non-terminal for longer than 3600s"),
            "{what}"
        );
        assert!(why.contains("unschedulable mover pod"), "{why}");
        assert!(fix.contains("--stuck-threshold"), "{fix}");
    }

    #[test]
    fn unrelated_false_conditions_do_not_block() {
        // Only registry conditions gate. A `Ready=False` mid-reconcile, or a
        // health condition, must not make a healthy young object "blocked".
        let s = snap_at(
            "Running",
            1,
            vec![
                condition("Ready", "False", "Running", "the mover Job is running"),
                condition(
                    kopiur_api::consts::INDEX_BLOB_HEALTH_CONDITION,
                    "False",
                    "TooManyIndexBlobs",
                    "index blob count is high",
                ),
                // A gate row that belongs to a DIFFERENT kind: the scope filter
                // must reject it on a Snapshot.
                condition(
                    kopiur_api::consts::SCHEDULE_RUNNABLE_CONDITION,
                    "False",
                    kopiur_api::consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
                    "not a Snapshot-scoped gate",
                ),
            ],
        );
        assert_eq!(snapshot_stuck(&s, now(), hour()), None);
    }

    #[test]
    fn readonly_repository_gate_warns_and_does_not_fail_the_run() {
        // A `Warn` registry row must not turn doctor red: a ReadOnly repository
        // is a legitimate deliberate configuration.
        let s = snap_at(
            "Pending",
            1,
            vec![condition(
                kopiur_api::consts::REPOSITORY_WRITABLE_CONDITION,
                "False",
                kopiur_api::consts::REPOSITORY_READ_ONLY_REASON,
                "repository nas is ReadOnly; backups are refused",
            )],
        );
        let outcome = check_stuck(
            &work(vec![s], vec![]),
            std::time::Duration::from_secs(3600),
            now(),
        );
        let Outcome::Warn(msg) = &outcome else {
            panic!("a Warn-severity gate must warn, not fail: {outcome:?}");
        };
        assert!(msg.contains("RepositoryWritable=False"), "{msg}");
        assert_eq!(report(vec![outcome]).exit_code(), 0);
    }

    #[test]
    fn an_unregistered_gate_reason_warns_naming_the_raw_reason() {
        // A gated condition tripped with a reason no row covers: a gate a newer
        // operator grew. Surfaced (the coarse `trips` filter) rather than
        // silently dropped, but only as a Warn — this build cannot know it.
        let s = snap_at(
            "Pending",
            1,
            vec![condition(
                kopiur_api::consts::MOVER_PERMITTED_CONDITION,
                "False",
                "SomeFutureRefusal",
                "refused for a reason from the future",
            )],
        );
        let Outcome::Warn(msg) = check_stuck(
            &work(vec![s], vec![]),
            std::time::Duration::from_secs(3600),
            now(),
        ) else {
            panic!("an unregistered reason must warn");
        };
        assert!(msg.contains("SomeFutureRefusal"), "{msg}");
        assert!(msg.contains("newer than the plugin"), "{msg}");
    }

    #[test]
    fn an_unregistered_gate_never_downgrades_an_overdue_object() {
        // Ordering guard: the Warn-level skew signal must not mask the Fail an
        // old object earns on its own.
        let s = snap_at(
            "Pending",
            180,
            vec![condition(
                kopiur_api::consts::MOVER_PERMITTED_CONDITION,
                "False",
                "SomeFutureRefusal",
                "refused for a reason from the future",
            )],
        );
        assert_eq!(snapshot_stuck(&s, now(), hour()), Some(StuckKind::Overdue));
    }

    #[test]
    fn a_blocked_schedule_fails_and_names_the_blocking_snapshot() {
        // #359 one kind removed: under `concurrencyPolicy: Forbid` no further
        // backups run, while every object involved looks healthy.
        let w = Work {
            snapshots: vec![],
            restores: vec![],
            degraded: vec![],
            policies: vec![],
            schedules: vec![schedule_with(vec![condition(
                kopiur_api::consts::SCHEDULE_RUNNABLE_CONDITION,
                "False",
                kopiur_api::consts::BLOCKED_ON_UNREADABLE_RUN_REASON,
                "Snapshot `nightly-7` holds this schedule's concurrency gate at phase `Quiescing`",
            )])],
        };
        let (what, ..) = fail_parts(&check_stuck(
            &w,
            std::time::Duration::from_secs(3600),
            now(),
        ));
        assert!(what.contains("snapshotschedule media/nightly"), "{what}");
        assert!(what.contains("ScheduleRunnable=False"), "{what}");
        assert!(what.contains("nightly-7"), "{what}");
    }

    #[test]
    fn a_healthy_schedule_is_not_reported() {
        assert_eq!(
            schedule_stuck(&schedule_with(vec![condition(
                kopiur_api::consts::SCHEDULE_RUNNABLE_CONDITION,
                "True",
                "Runnable",
                "the schedule's concurrency gate is clear",
            )])),
            None
        );
    }

    // --- snapshot policies (#368 M10: the RepositoriesReady gate) ------------

    fn policy_with(conditions: Vec<serde_json::Value>) -> SnapshotPolicy {
        serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "SnapshotPolicy",
            "metadata": { "name": "pg", "namespace": "media" },
            "spec": {
                "repositories": [
                    { "kind": "Repository", "name": "nas" },
                    { "kind": "Repository", "name": "offsite" },
                ],
                "sources": [ { "pvc": { "name": "data" } } ],
            },
            "status": { "conditions": conditions },
        }))
        .expect("policy fixture")
    }

    #[test]
    fn a_repo_gated_policy_warns_and_names_the_not_ready_repos() {
        // The recipe-level park (#368): part of a multi-repo fleet is down, the
        // ready subset keeps processing, and nothing phase-shaped says so. The
        // registry row is Warn-severity (a deliberately-parked repository is a
        // plausible configuration), so doctor surfaces it without going red.
        let w = Work {
            snapshots: vec![],
            restores: vec![],
            schedules: vec![],
            degraded: vec![],
            policies: vec![policy_with(vec![condition(
                kopiur_api::consts::REPOSITORIES_READY_CONDITION,
                "False",
                kopiur_api::consts::REPOSITORY_NOT_READY_REASON,
                "repository(ies) not Ready: Repository/media/offsite — backups, retention, \
                 adoption and verification against them are deferred until they recover",
            )])],
        };
        let outcome = check_stuck(&w, std::time::Duration::from_secs(3600), now());
        let Outcome::Warn(msg) = outcome else {
            panic!("expected Warn, got {outcome:?}");
        };
        assert!(msg.contains("snapshotpolicy media/pg"), "{msg}");
        assert!(msg.contains("RepositoriesReady=False"), "{msg}");
        assert!(msg.contains("Repository/media/offsite"), "{msg}");
    }

    #[test]
    fn a_healthy_or_cleared_policy_is_not_reported() {
        // No conditions at all (a never-gated policy)…
        assert_eq!(policy_stuck(&policy_with(vec![])), None);
        // …and a cleared gate (True) both stay silent.
        assert_eq!(
            policy_stuck(&policy_with(vec![condition(
                kopiur_api::consts::REPOSITORIES_READY_CONDITION,
                "True",
                "AllRepositoriesReady",
                "every referenced repository is Ready",
            )])),
            None
        );
    }

    // --- repositories --------------------------------------------------------

    #[test]
    fn a_held_mass_deletion_breaker_fails_the_repository_check() {
        // Phase-green but blocked: the repository is Ready while a whole
        // deletion wave is frozen awaiting acknowledgement.
        let repo = repo_with(
            "Ready",
            vec![condition(
                kopiur_api::consts::MASS_DELETION_HELD_CONDITION,
                "True",
                kopiur_api::consts::MASS_DELETION_THRESHOLD_EXCEEDED_REASON,
                "12 pending deletions are at/above the threshold of 10; run: kubectl annotate …",
            )],
        );
        let (what, ..) = fail_parts(&check_repos_ready(&[repo]));
        assert!(what.contains("Repository/nas"), "{what}");
        assert!(what.contains("MassDeletionHeld=True"), "{what}");
        assert!(what.contains("kubectl annotate"), "{what}");
    }

    #[test]
    fn a_ready_repository_with_no_gates_passes() {
        assert!(matches!(
            check_repos_ready(&[repo_with(
                "Ready",
                vec![condition("Ready", "True", "Connected", "connected")]
            )]),
            Outcome::Pass
        ));
    }

    #[test]
    fn an_unregistered_repository_gate_reason_warns() {
        let repo = repo_with(
            "Ready",
            vec![condition(
                kopiur_api::consts::MASS_DELETION_HELD_CONDITION,
                "True",
                "SomeFutureHold",
                "held for a reason from the future",
            )],
        );
        let Outcome::Warn(msg) = check_repos_ready(&[repo]) else {
            panic!("an unregistered repository gate must warn");
        };
        assert!(msg.contains("SomeFutureHold"), "{msg}");
        // Naming the skew without naming the remedy is half a report: this Warn
        // carries no `fix:` line of its own, so the upgrade hint has to be in it.
        assert!(msg.contains(UPGRADE_PLUGIN_FIX), "{msg}");
    }

    #[test]
    fn an_unready_repository_still_fails_with_its_ready_message() {
        let repo = repo_with(
            "Degraded",
            vec![condition(
                "Ready",
                "False",
                "ConnectFailed",
                "credentials rejected",
            )],
        );
        let (what, ..) = fail_parts(&check_repos_ready(&[repo]));
        assert!(what.contains("Repository/nas (Degraded"), "{what}");
        assert!(what.contains("credentials rejected"), "{what}");
    }

    // --- recent failures -----------------------------------------------------

    /// A `Failed` object whose kstatus failure markers transitioned `n` minutes
    /// ago (what `io::set_ready` writes at the terminal transition).
    fn failed_snapshot(name: &str, transition_minutes_ago: i64) -> Snapshot {
        let at = (now() - chrono::Duration::minutes(transition_minutes_ago)).to_rfc3339();
        snapshot(
            serde_json::json!({
                "name": name,
                "namespace": "media",
                "creationTimestamp": ago(transition_minutes_ago + 5),
            }),
            serde_json::json!({
                "phase": "Failed",
                "conditions": [
                    { "type": "Ready", "status": "False", "reason": "MoverJobFailed",
                      "message": "the mover Job failed: kopia could not connect",
                      "lastTransitionTime": at },
                    { "type": "Stalled", "status": "True", "reason": "MoverJobFailed",
                      "message": "the mover Job failed: kopia could not connect",
                      "lastTransitionTime": at },
                ],
            }),
        )
    }

    #[test]
    fn recent_failed_snapshot_fails_doctor() {
        let w = work(vec![failed_snapshot("nightly-1", 30)], vec![]);
        let (what, why, fix) = fail_parts(&check_recent_failures(
            &w,
            std::time::Duration::from_secs(24 * 3600),
            now(),
        ));
        assert!(what.contains("snapshot media/nightly-1"), "{what}");
        assert!(what.contains("kopia could not connect"), "{what}");
        assert!(why.contains("did not happen"), "{why}");
        assert!(fix.contains("kubectl kopiur logs"), "{fix}");
    }

    #[test]
    fn old_failed_snapshot_warns_not_fails() {
        // Retained history (`failedJobsHistoryLimit` keeps these by design)
        // must not leave a healthy install permanently red.
        let w = work(vec![failed_snapshot("nightly-1", 60 * 24 * 7)], vec![]);
        let outcome = check_recent_failures(&w, std::time::Duration::from_secs(24 * 3600), now());
        let Outcome::Warn(msg) = &outcome else {
            panic!("an old failure must warn: {outcome:?}");
        };
        assert!(msg.contains("retained as history"), "{msg}");
        assert_eq!(report(vec![outcome]).exit_code(), 0);
    }

    /// #695: 131 retained failures produced a Warn that named five of them in
    /// full and gave no hint where they came from or when they go away. The
    /// sentence is now a summary that says why they are kept and how to clear
    /// them; the per-object list stays in `objects`.
    #[test]
    fn retained_history_is_summarized_with_why_and_how_it_is_purged() {
        let mut snaps: Vec<Snapshot> = (0..12)
            .map(|i| failed_snapshot(&format!("hourly-{i}"), 60 * 24 * 21 - i * 60))
            .collect();
        let mut other = failed_snapshot("nightly-0", 60 * 24 * 20);
        other.metadata.namespace = Some("id".into());
        snaps.push(other);
        let w = work(snaps, vec![]);
        let (outcome, objects) =
            recent_failures(&w, std::time::Duration::from_secs(24 * 3600), now());
        let Outcome::Warn(msg) = &outcome else {
            panic!("history alone must warn: {outcome:?}");
        };
        assert!(
            msg.starts_with("13 failed object(s) retained as history, none in the last 24h"),
            "the window reads as a duration, not 86400s: {msg}"
        );
        assert!(msg.contains("by namespace: id 1; media 12"), "{msg}");
        assert!(
            msg.contains("failedJobsHistoryLimit"),
            "why they are kept: {msg}"
        );
        assert!(
            msg.contains("kubectl delete snapshot"),
            "how to clear: {msg}"
        );
        assert!(
            !msg.contains("hourly-3") && !msg.contains("kopia could not connect"),
            "no per-object dump in the sentence: {msg}"
        );
        assert_eq!(objects.len(), 13, "every object is still a finding");
        assert!(objects.iter().all(|o| o.severity == FindingSeverity::Warn));
    }

    /// A Warning Event on a kopiur Snapshot, last seen `minutes_ago`.
    fn warning_event(name: &str, reason: &str, minutes_ago: i64) -> Event {
        serde_json::from_value(serde_json::json!({
            "metadata": { "name": format!("{name}.{reason}"), "namespace": "media",
                          "creationTimestamp": ago(minutes_ago) },
            "eventTime": (now() - chrono::Duration::minutes(minutes_ago))
                .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            "type": "Warning",
            "reason": reason,
            "note": format!("{reason} on {name}"),
            "regarding": { "apiVersion": kopiur_api::consts::API_VERSION,
                           "kind": "Snapshot", "namespace": "media", "name": name },
        }))
        .expect("event fixture")
    }

    /// Greptile on #703: the five-entry cap kept warnings in ALPHABETICAL
    /// order, so with more than five distinct warnings an older `A…` reason
    /// could hide the newest failure. The cap must keep the newest five, and a
    /// repeated warning sorts by its LATEST occurrence.
    #[test]
    fn the_warnings_cap_keeps_the_newest_not_the_alphabetically_first() {
        let mut events: Vec<Event> = ["A1", "A2", "A3", "A4", "A5"]
            .iter()
            .enumerate()
            .map(|(i, r)| warning_event("old", r, 50 - i as i64))
            .collect();
        // The newest failure has the alphabetically LAST reason.
        events.push(warning_event("new", "ZNewestFailure", 1));
        // A repeat of A1, seen just now: its latest occurrence is what counts,
        // and it is listed once.
        events.push(warning_event("old", "A1", 0));
        let lines = recent_warnings(&events, now());
        assert_eq!(lines.len(), 6, "deduplicated: {lines:?}");
        assert!(lines[0].starts_with("A1 "), "newest first: {lines:?}");
        assert!(
            lines[1].starts_with("ZNewestFailure "),
            "newest first: {lines:?}"
        );
        let note = warnings_note(&lines);
        assert!(
            note.contains("ZNewestFailure"),
            "the newest warning must survive the cap: {note}"
        );
        assert!(!note.contains("A2 "), "the oldest falls off: {note}");
    }

    /// Greptile on #703: a retained failure that still OWNS a kopia snapshot
    /// (it failed after the snapshot was written, e.g. an `afterSnapshot`
    /// hook) is a real restore point. The "delete the ones you have diagnosed"
    /// advice would, under the default `deletionPolicy: Delete`, destroy it.
    /// The note must say so and give the way to drop only the row.
    #[test]
    fn retained_failures_that_own_a_backup_are_never_advised_away() {
        let mut owning = failed_snapshot("hook-failed", 60 * 24 * 7);
        owning.status.as_mut().unwrap().snapshot = Some(
            serde_json::from_value(serde_json::json!({
                "kopiaSnapshotID": "k123",
                "identity": { "username": "u", "hostname": "h", "sourcePath": "/d" },
            }))
            .expect("snapshot info fixture"),
        );
        let plain = failed_snapshot("connect-failed", 60 * 24 * 7);
        let (outcome, objects) = recent_failures(
            &work(vec![owning, plain], vec![]),
            std::time::Duration::from_secs(24 * 3600),
            now(),
        );
        let Outcome::Warn(msg) = &outcome else {
            panic!("history warns: {outcome:?}");
        };
        assert!(
            msg.contains("1 of them still own a kopia snapshot"),
            "the note names the backup-owning failures: {msg}"
        );
        assert!(
            msg.contains("deletionPolicy") && msg.contains("Retain"),
            "the note says how to keep the backup while dropping the row: {msg}"
        );
        let owning = objects.iter().find(|o| o.name == "hook-failed").unwrap();
        assert!(
            owning
                .fix
                .as_deref()
                .is_some_and(|f| f.contains("\"deletionPolicy\":\"Retain\"")),
            "the finding carries the exact patch: {:?}",
            owning.fix
        );
        let plain = objects.iter().find(|o| o.name == "connect-failed").unwrap();
        assert_eq!(
            plain.fix, None,
            "a backup-less failure needs no such warning"
        );
    }

    #[test]
    fn recent_warnings_are_capped_with_a_count_of_the_rest() {
        let many: Vec<String> = (0..12)
            .map(|i| format!("Reason ns/obj-{i}: note"))
            .collect();
        let note = warnings_note(&many);
        assert!(note.starts_with("12 warning(s)"), "{note}");
        assert!(note.contains("obj-4"), "{note}");
        assert!(!note.contains("obj-5"), "{note}");
        assert!(note.contains("(+7 more"), "{note}");
        let few = warnings_note(&many[..2]);
        assert!(!few.contains("more"), "{few}");
    }

    #[test]
    fn check_ids_are_kebab_case_variant_names_and_severity_is_exhaustive() {
        assert_eq!(DoctorCheck::CrdsInstalled.id(), "crds-installed");
        assert_eq!(DoctorCheck::RecentFailures.id(), "recent-failures");
        let ids: BTreeSet<String> = DoctorCheck::ALL.iter().map(|c| c.id()).collect();
        assert_eq!(ids.len(), DoctorCheck::ALL.len(), "ids are unique");
        assert_eq!(Outcome::Pass.severity(), Severity::Pass);
        assert_eq!(Outcome::Warn(String::new()).severity(), Severity::Warn);
        assert_eq!(doctor_scope(None), Scope::All);
        assert_eq!(
            doctor_scope(Some("media")),
            Scope::Namespace("media".into())
        );
    }

    #[test]
    fn a_recent_failure_reports_the_older_ones_alongside_it() {
        let w = work(
            vec![
                failed_snapshot("nightly-1", 30),
                failed_snapshot("nightly-0", 60 * 24 * 7),
            ],
            vec![],
        );
        let (what, ..) = fail_parts(&check_recent_failures(
            &w,
            std::time::Duration::from_secs(24 * 3600),
            now(),
        ));
        assert!(what.contains("nightly-1"), "{what}");
        assert!(what.contains("plus 1 older failure(s)"), "{what}");
    }

    #[test]
    fn succeeded_work_is_not_a_failure() {
        let w = work(vec![snap_at("Succeeded", 30, vec![])], vec![]);
        assert!(matches!(
            check_recent_failures(&w, std::time::Duration::from_secs(24 * 3600), now()),
            Outcome::Pass
        ));
    }

    #[test]
    fn a_failure_with_no_dating_information_warns_rather_than_failing_forever() {
        let s = serde_json::from_value::<Snapshot>(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Snapshot",
            "metadata": { "name": "orphan", "namespace": "media" },
            "spec": {},
            "status": { "phase": "Failed" },
        }))
        .expect("snapshot fixture");
        assert!(matches!(
            check_recent_failures(
                &work(vec![s], vec![]),
                std::time::Duration::from_secs(24 * 3600),
                now()
            ),
            Outcome::Warn(_)
        ));
    }

    #[test]
    fn a_readonly_repository_failure_warns_instead_of_failing_doctor() {
        // The registry's severity is authoritative on the TERMINAL path too.
        // The ReadOnly writer sets `phase: Failed` in the same status patch, so
        // a repository flipped to `mode: ReadOnly` for a migration produces a
        // fresh Failed Snapshot every schedule slot. Windowing those as current
        // problems would exit 1 for the whole migration — which the row's own
        // "a green/red verdict must not hinge on it" forbids.
        let at = (now() - chrono::Duration::minutes(5)).to_rfc3339();
        let s = snapshot(
            serde_json::json!({
                "name": "nightly-1",
                "namespace": "media",
                "creationTimestamp": ago(10),
            }),
            serde_json::json!({
                "phase": "Failed",
                "conditions": [
                    { "type": "Ready", "status": "False", "reason": "RepositoryReadOnly",
                      "message": "refused", "lastTransitionTime": at },
                    { "type": kopiur_api::consts::REPOSITORY_WRITABLE_CONDITION,
                      "status": "False",
                      "reason": kopiur_api::consts::REPOSITORY_READ_ONLY_REASON,
                      "message": "repository nas is ReadOnly; backups are refused",
                      "lastTransitionTime": at },
                ],
            }),
        );
        let outcome = check_recent_failures(
            &work(vec![s], vec![]),
            std::time::Duration::from_secs(24 * 3600),
            now(),
        );
        let Outcome::Warn(msg) = &outcome else {
            panic!("a Warn-severity gate must explain, not fail: {outcome:?}");
        };
        assert!(
            msg.contains("explained by a deliberate configuration"),
            "{msg}"
        );
        assert!(msg.contains("RepositoryWritable=False"), "{msg}");
        assert!(msg.contains("repository nas is ReadOnly"), "{msg}");
        assert_eq!(report(vec![outcome]).exit_code(), 0);
    }

    #[test]
    fn a_gate_explained_failure_is_listed_but_never_counted_as_recent() {
        // A genuine recent failure still fails — and the explained one is
        // listed alongside it, not swallowed and not added to the count.
        let at = (now() - chrono::Duration::minutes(5)).to_rfc3339();
        let readonly = snapshot(
            serde_json::json!({ "name": "ro-1", "namespace": "media", "creationTimestamp": ago(10) }),
            serde_json::json!({
                "phase": "Failed",
                "conditions": [
                    { "type": kopiur_api::consts::REPOSITORY_WRITABLE_CONDITION,
                      "status": "False",
                      "reason": kopiur_api::consts::REPOSITORY_READ_ONLY_REASON,
                      "message": "repository nas is ReadOnly", "lastTransitionTime": at },
                ],
            }),
        );
        let w = work(vec![readonly, failed_snapshot("nightly-1", 30)], vec![]);
        let (what, ..) = fail_parts(&check_recent_failures(
            &w,
            std::time::Duration::from_secs(24 * 3600),
            now(),
        ));
        assert!(what.starts_with("1 failed in the last"), "{what}");
        assert!(what.contains("nightly-1"), "{what}");
        assert!(what.contains("ro-1"), "{what}");
    }

    // --- one finding per object ----------------------------------------------

    #[test]
    fn a_blocked_snapshot_is_one_failing_finding_with_the_gate_fix() {
        let w = work(
            vec![snap_at("Pending", 1, vec![mover_blocked_condition()])],
            vec![],
        );
        let (_, objects) = stuck(&w, std::time::Duration::from_secs(3600), now());
        assert_eq!(objects.len(), 1, "{objects:?}");
        let finding = &objects[0];
        assert_eq!(finding.kind, FindingKind::Snapshot);
        assert_eq!(finding.namespace.as_deref(), Some("media"));
        assert_eq!(finding.name, "nightly-1");
        assert_eq!(finding.severity, FindingSeverity::Fail);
        assert!(
            finding.message.contains("PrivilegedMoverNotPermitted"),
            "{}",
            finding.message
        );
        assert!(
            !finding.message.contains("snapshot media/nightly-1"),
            "the object is named by its fields, not repeated in the message: {}",
            finding.message
        );
        assert!(
            finding
                .fix
                .as_deref()
                .is_some_and(|f| f.contains("operator's own diagnosis")),
            "{:?}",
            finding.fix
        );
    }

    #[test]
    fn failures_are_dated_and_only_recent_unexplained_ones_fail() {
        let at = (now() - chrono::Duration::minutes(5)).to_rfc3339();
        let readonly = snapshot(
            serde_json::json!({ "name": "ro-1", "namespace": "media", "creationTimestamp": ago(10) }),
            serde_json::json!({
                "phase": "Failed",
                "conditions": [
                    { "type": kopiur_api::consts::REPOSITORY_WRITABLE_CONDITION,
                      "status": "False",
                      "reason": kopiur_api::consts::REPOSITORY_READ_ONLY_REASON,
                      "message": "repository nas is ReadOnly", "lastTransitionTime": at },
                ],
            }),
        );
        let w = work(
            vec![
                failed_snapshot("nightly-1", 30),
                failed_snapshot("nightly-0", 60 * 24 * 7),
                readonly,
            ],
            vec![],
        );
        let (_, objects) = recent_failures(&w, std::time::Duration::from_secs(24 * 3600), now());
        let severity = |name: &str| {
            objects
                .iter()
                .find(|o| o.name == name)
                .map(|o| o.severity)
                .unwrap_or_else(|| panic!("{name} missing from {objects:?}"))
        };
        assert_eq!(severity("nightly-1"), FindingSeverity::Fail);
        assert_eq!(severity("nightly-0"), FindingSeverity::Warn, "history");
        assert_eq!(severity("ro-1"), FindingSeverity::Warn, "explained");
        let recent = objects.iter().find(|o| o.name == "nightly-1").unwrap();
        assert_eq!(
            recent.message,
            "the mover Job failed: kopia could not connect"
        );
        assert_eq!(
            recent.at,
            Some(now() - chrono::Duration::minutes(30)),
            "a failure carries when it happened"
        );
    }

    #[test]
    fn an_unready_repository_is_a_finding_on_that_repository() {
        let (_, objects) = repos_ready(&[named_repo("nas", "media", "Failed", "bucket gone")]);
        assert_eq!(
            objects,
            vec![ObjectFinding {
                kind: FindingKind::Repository,
                namespace: Some("media".into()),
                name: "nas".into(),
                severity: FindingSeverity::Fail,
                message: "not Ready (Failed: bucket gone)".into(),
                fix: None,
                at: None,
            }]
        );
    }

    #[test]
    fn a_replication_names_itself_once_per_problem() {
        let items = [replication(
            serde_json::json!({ "suspend": true }),
            serde_json::json!({ "phase": "Succeeded" }),
        )];
        let repos = vec![named_repo("src", "media", "Ready", "")];
        let (_, objects) = snapshot_replications(&items, Some(&repos), false);
        let summary: Vec<(FindingKind, &str, FindingSeverity, &str)> = objects
            .iter()
            .map(|o| (o.kind, o.name.as_str(), o.severity, o.message.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    FindingKind::SnapshotReplication,
                    "to-offsite",
                    FindingSeverity::Fail,
                    "destinationRef Repository dst does not resolve to any listed repository"
                ),
                (
                    FindingKind::SnapshotReplication,
                    "to-offsite",
                    FindingSeverity::Warn,
                    "is suspended (spec.suspend: true); no replication runs until resumed"
                ),
            ]
        );
    }

    // --- per-kind list degradation ------------------------------------------

    fn forbidden(resource: &str) -> Outcome {
        degraded_for("list", resource, None, &forbidden_error())
    }

    /// What `work_checks` does with a verdict: fold the degradations, then
    /// apply the Pass + denial rule.
    fn merged(base: Outcome, w: &Work) -> CheckResult {
        let (outcome, denied) = merge_degradation(base, &w.degraded);
        CheckResult::with_denials(DoctorCheck::NoStuckWork, outcome, Vec::new(), denied)
    }

    #[test]
    fn one_unlistable_kind_does_not_hide_a_blocked_object_in_another() {
        // A kubeconfig without `list snapshotschedules` is ordinary. Discarding
        // the Snapshots that DID list would exit 0 with a wedged Snapshot right
        // there — the failure mode under repair, one kind over.
        let mut w = work(
            vec![snap_at("Pending", 1, vec![mover_blocked_condition()])],
            vec![],
        );
        w.degraded.push(forbidden("snapshotschedules"));
        let result = merged(
            check_stuck(&w, std::time::Duration::from_secs(3600), now()),
            &w,
        );
        let (what, ..) = fail_parts(&result.outcome);
        assert!(what.contains("snapshot media/nightly-1"), "{what}");
        assert!(what.contains("MoverPermitted=False"), "{what}");
        assert_eq!(
            result.denied,
            vec![Denial::new("list", "snapshotschedules", None)],
            "the refused listing must be named alongside the finding"
        );
        assert!(
            !what.contains("snapshotschedules"),
            "a refusal travels as a denial, not as words in the finding: {what}"
        );
    }

    /// A kind nobody could read is not a kind anybody verified: a clean result
    /// over a refused listing is NotPermitted, never a Pass (and no longer a
    /// Warn — it says nothing about the cluster).
    #[test]
    fn a_refused_listing_with_no_findings_is_not_permitted() {
        let mut w = work(vec![snap_at("Pending", 1, vec![])], vec![]);
        w.degraded.push(forbidden("snapshotschedules"));
        let result = merged(
            check_stuck(&w, std::time::Duration::from_secs(3600), now()),
            &w,
        );
        let Outcome::NotPermitted(denied) = &result.outcome else {
            panic!("a refused listing with nothing else found must be NotPermitted: {result:?}");
        };
        assert_eq!(denied, &[Denial::new("list", "snapshotschedules", None)]);
        assert_eq!(&result.denied, denied);
    }

    /// A listing that failed for another reason still warns, and a refusal
    /// beside it rides along as a denial.
    #[test]
    fn an_unreachable_listing_with_no_findings_still_warns() {
        let mut w = work(vec![], vec![]);
        w.degraded.push(degraded_for(
            "list",
            "restores",
            None,
            &api_error(500, "InternalError", "etcd timeout"),
        ));
        w.degraded.push(forbidden("snapshotschedules"));
        let result = merged(
            check_stuck(&w, std::time::Duration::from_secs(3600), now()),
            &w,
        );
        let Outcome::Warn(msg) = &result.outcome else {
            panic!("an unreachable listing must warn: {result:?}");
        };
        assert_eq!(msg, "cannot list restores: 500 InternalError: etcd timeout");
        assert_eq!(
            result.denied,
            vec![Denial::new("list", "snapshotschedules", None)]
        );
    }

    /// The same rule end to end through `work_checks`, for both work checks.
    #[test]
    fn work_checks_report_a_refused_listing_as_not_permitted() {
        let mut w = work(vec![], vec![]);
        w.degraded.push(forbidden("snapshotschedules"));
        let rows = work_checks(&w, &params_for(None), now());
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row.outcome.severity(), Severity::NotPermitted, "{row:?}");
            assert_eq!(
                row.denied,
                vec![Denial::new("list", "snapshotschedules", None)]
            );
        }
    }

    #[test]
    fn credentials_follow_an_unlistable_repository_kind() {
        let refused = forbidden("repositories");
        let Outcome::NotPermitted(denied) = credentials_without_repos(&refused) else {
            panic!("refused repositories make the credentials check not permitted");
        };
        assert_eq!(denied, vec![Denial::new("list", "repositories", None)]);
        let Outcome::Warn(msg) = credentials_without_repos(&Outcome::Warn("x".into())) else {
            panic!("any other reason is a skip");
        };
        assert_eq!(msg, "skipped (repositories not listable)");
    }

    // --- which Secret the controller's connect proves --------------------------

    /// An S3 `ClusterRepository`, Ready on a recorded connect: the password
    /// Secret in `password_ns` (absent = no namespace on the reference), the
    /// backend-auth Secret `s3-keys` in `auth_ns`.
    fn s3_cluster_repo(password_ns: Option<&str>, auth_ns: Option<&str>) -> RepoSummary {
        let mut password = serde_json::json!({ "name": "kopia-pw", "key": "KOPIA_PASSWORD" });
        if let Some(ns) = password_ns {
            password["namespace"] = ns.into();
        }
        let mut auth = serde_json::json!({ "name": "s3-keys" });
        if let Some(ns) = auth_ns {
            auth["namespace"] = ns.into();
        }
        let repo: ClusterRepository = serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "ClusterRepository",
            "metadata": { "name": "ragnar", "generation": 3 },
            "spec": {
                "backend": { "s3": { "bucket": "backups", "auth": { "secretRef": auth } } },
                "encryption": { "passwordSecretRef": password },
                "allowedNamespaces": { "all": true }
            },
            "status": ready_status(),
        }))
        .expect("cluster repository fixture");
        summarize_cluster_repository(&repo)
    }

    /// A namespaced S3 `Repository` in `media`, Ready on a recorded connect.
    fn s3_repo() -> RepoSummary {
        let repo: Repository = serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Repository",
            "metadata": { "name": "nas", "namespace": "media", "generation": 3 },
            "spec": {
                "backend": { "s3": { "bucket": "backups", "auth": { "secretRef": { "name": "s3-keys" } } } },
                "encryption": { "passwordSecretRef": { "name": "kopia-pw", "key": "KOPIA_PASSWORD" } }
            },
            "status": ready_status(),
        }))
        .expect("repository fixture");
        summarize_repository(&repo)
    }

    fn target(
        namespace: Option<&str>,
        name: &str,
        role: SecretRole,
        evidence: ConnectEvidence,
    ) -> CredentialTarget {
        CredentialTarget {
            namespace: namespace.map(str::to_string),
            name: name.to_string(),
            role,
            evidence,
        }
    }

    #[test]
    fn secret_evidence_needs_the_secret_to_be_the_one_the_connect_loaded() {
        assert_eq!(
            secret_evidence(covered(), Some("media"), Some("media")),
            covered()
        );
        assert_eq!(
            secret_evidence(covered(), Some("vault"), Some("media")),
            ConnectEvidence::None,
            "a Secret of the same name in another namespace is another object"
        );
        assert_eq!(
            secret_evidence(covered(), None, Some("media")),
            ConnectEvidence::None
        );
        assert_eq!(
            secret_evidence(covered(), Some("media"), None),
            ConnectEvidence::None
        );
        assert_eq!(
            secret_evidence(covered(), None, None),
            ConnectEvidence::None
        );
        assert_eq!(
            secret_evidence(ConnectEvidence::None, Some("media"), Some("media")),
            ConnectEvidence::None,
            "no repository evidence, nothing to pass on"
        );
    }

    /// A namespaced Repository's mover Job loads both Secrets from the
    /// repository's namespace: both are covered.
    #[test]
    fn a_namespaced_repository_covers_both_of_its_secrets() {
        assert_eq!(
            credential_targets(&s3_repo(), None),
            vec![
                target(Some("media"), "kopia-pw", SecretRole::Password, covered()),
                target(Some("media"), "s3-keys", SecretRole::BackendAuth, covered()),
            ]
        );
    }

    /// The issue reporter's shape: an S3 ClusterRepository with both Secrets
    /// in the operator's namespace. The bootstrap Job ran there and loaded
    /// both: both are covered.
    #[test]
    fn a_cluster_repository_covers_an_auth_secret_in_the_password_secrets_namespace() {
        let repo = s3_cluster_repo(Some("kopiur-system"), Some("kopiur-system"));
        assert_eq!(
            connect_namespace(&repo, None).as_deref(),
            Some("kopiur-system")
        );
        assert_eq!(
            credential_targets(&repo, None),
            vec![
                target(
                    Some("kopiur-system"),
                    "kopia-pw",
                    SecretRole::Password,
                    covered()
                ),
                target(
                    Some("kopiur-system"),
                    "s3-keys",
                    SecretRole::BackendAuth,
                    covered()
                ),
            ]
        );
    }

    /// The bootstrap loads the auth Secret by name from the PASSWORD Secret's
    /// namespace, whatever the auth reference says. So an auth reference naming
    /// another namespace points at an object no connect loaded: not covered.
    #[test]
    fn a_cluster_repository_does_not_cover_an_auth_secret_in_another_namespace() {
        let repo = s3_cluster_repo(Some("kopiur-system"), Some("vault"));
        assert_eq!(
            credential_targets(&repo, None),
            vec![
                target(
                    Some("kopiur-system"),
                    "kopia-pw",
                    SecretRole::Password,
                    covered()
                ),
                target(
                    Some("vault"),
                    "s3-keys",
                    SecretRole::BackendAuth,
                    ConnectEvidence::None
                ),
            ]
        );
    }

    /// An in-process filesystem repository has one Secret, the password, and
    /// the controller read it itself.
    #[test]
    fn an_in_process_filesystem_repository_has_only_its_password_secret() {
        let repo = repo_connected(ready_status(), 3, false);
        assert!(connects_in_process(&repo.backend));
        assert_eq!(
            credential_targets(&repo, None),
            vec![target(
                Some("media"),
                "creds",
                SecretRole::Password,
                covered()
            )]
        );
        // With a volume it bootstraps in a mover Job instead.
        assert!(!connects_in_process(&s3_repo().backend));
    }

    /// A ClusterRepository password reference with no namespace is read from
    /// the operator's namespace, as the controller does. Doctor used to fail
    /// it outright on a working repository.
    #[test]
    fn a_cluster_password_reference_without_a_namespace_defaults_to_the_operators() {
        let repo = s3_cluster_repo(None, Some("kopiur-system"));
        assert_eq!(
            credential_targets(&repo, Some("kopiur-system")),
            vec![
                target(
                    Some("kopiur-system"),
                    "kopia-pw",
                    SecretRole::Password,
                    covered()
                ),
                target(
                    Some("kopiur-system"),
                    "s3-keys",
                    SecretRole::BackendAuth,
                    covered()
                ),
            ]
        );
        // The operator's namespace is not known: no namespace, and no evidence.
        let unknown = credential_targets(&repo, None);
        assert_eq!(
            unknown[0],
            target(
                None,
                "kopia-pw",
                SecretRole::Password,
                ConnectEvidence::None
            )
        );
        assert_eq!(unknown[1].evidence, ConnectEvidence::None);

        // A backend-auth reference has no such default in the controller, so
        // doctor gives it none either.
        let no_auth_ns = credential_targets(
            &s3_cluster_repo(Some("kopiur-system"), None),
            Some("kopiur-system"),
        );
        assert_eq!(
            no_auth_ns[1],
            target(
                None,
                "s3-keys",
                SecretRole::BackendAuth,
                ConnectEvidence::None
            )
        );
    }

    // --- against a mock apiserver ----------------------------------------------

    /// #798, the reporter's case end to end: an S3 ClusterRepository, both
    /// Secret reads refused, the repository Ready on a recorded mover connect.
    #[tokio::test]
    async fn a_cluster_repository_with_refused_secrets_passes_on_the_mover_connect() {
        let log = crate::testutil::RequestLog::default();
        let ctx = mock_ctx(secrets_refused(log.clone()));
        let repo = s3_cluster_repo(Some("kopiur-system"), Some("kopiur-system"));
        let result = check_credentials(&ctx, &[repo], Some("kopiur-system")).await;
        assert_eq!(
            log.lock().unwrap().as_slice(),
            [
                "GET /api/v1/namespaces/kopiur-system/secrets/kopia-pw",
                "GET /api/v1/namespaces/kopiur-system/secrets/s3-keys",
            ]
        );
        assert!(matches!(result.outcome, Outcome::Pass), "{result:?}");
        assert_eq!(
            result.denied,
            vec![Denial::new("get", "secrets", Some("kopiur-system"))]
        );
        assert_eq!(
            result.note.as_deref(),
            Some("2 Secrets are not readable by you; the controller connected with each")
        );
    }

    /// The same repository with its auth Secret referenced in another
    /// namespace: the connect did not load that object, so the check is not
    /// permitted and names only that Secret.
    #[tokio::test]
    async fn an_auth_secret_in_another_namespace_stays_not_permitted_and_is_named() {
        let ctx = mock_ctx(secrets_refused(crate::testutil::RequestLog::default()));
        let repo = s3_cluster_repo(Some("kopiur-system"), Some("vault"));
        let result = check_credentials(&ctx, &[repo], Some("kopiur-system")).await;
        let Outcome::NotPermitted(denied) = &result.outcome else {
            panic!("an unproven auth Secret must be NotPermitted: {result:?}");
        };
        assert_eq!(
            denied,
            &[
                Denial::new("get", "secrets", Some("kopiur-system")),
                Denial::new("get", "secrets", Some("vault")),
            ],
            "both reads were refused, and both are listed"
        );
        assert_eq!(
            result.note.as_deref(),
            Some("Secret vault/s3-keys was not checked"),
            "only the Secret no connect vouches for is named"
        );
    }

    /// The CLI does not know where the operator runs. When a ClusterRepository
    /// password reference needs the default, doctor finds the controller
    /// Deployment's namespace — and makes no such request when nothing needs it.
    #[tokio::test]
    async fn the_operator_namespace_is_looked_up_only_when_a_reference_needs_it() {
        let deployments = |log: crate::testutil::RequestLog| {
            crate::testutil::mock_client(log, |_method, path| {
                assert!(
                    path.ends_with("/deployments"),
                    "unexpected request to {path}"
                );
                (
                    http::StatusCode::OK,
                    serde_json::json!({
                        "kind": "DeploymentList", "apiVersion": "apps/v1", "metadata": {},
                        "items": [{ "metadata": { "name": "kopiur-controller", "namespace": "backups" } }]
                    }),
                )
            })
        };
        let log = crate::testutil::RequestLog::default();
        let ctx = mock_ctx(deployments(log.clone()));
        let needs_it = [s3_cluster_repo(None, Some("backups"))];
        assert_eq!(
            operator_namespace(&ctx, None, &needs_it).await.as_deref(),
            Some("backups")
        );
        assert_eq!(log.lock().unwrap().len(), 1);

        let log = crate::testutil::RequestLog::default();
        let ctx = mock_ctx(deployments(log.clone()));
        let explicit = [
            s3_cluster_repo(Some("kopiur-system"), Some("kopiur-system")),
            s3_repo(),
        ];
        assert_eq!(operator_namespace(&ctx, None, &explicit).await, None);
        assert_eq!(
            operator_namespace(&ctx, Some("kopiur-system"), &needs_it)
                .await
                .as_deref(),
            Some("kopiur-system"),
            "a caller that knows is believed"
        );
        assert!(
            log.lock().unwrap().is_empty(),
            "no lookup when none is needed"
        );
    }

    fn mock_ctx(client: kube::Client) -> OpsCtx {
        OpsCtx {
            client,
            namespace: "kopiur-system".to_string(),
            scope: Scope::All,
            field_manager: "kopiur-test".to_string(),
        }
    }

    /// A client whose every Secret read is refused, as the console's
    /// impersonated users are.
    fn secrets_refused(log: crate::testutil::RequestLog) -> kube::Client {
        crate::testutil::mock_client(log, |_method, path| {
            if path.contains("/secrets/") {
                crate::testutil::forbidden_status("secrets \"creds\" is forbidden")
            } else {
                (http::StatusCode::OK, serde_json::json!({ "items": [] }))
            }
        })
    }

    /// #798, the credentials half: the Secret GET is refused, the repository
    /// is Ready on a connect the controller made with that Secret. A Pass that
    /// still says the read was denied.
    #[tokio::test]
    async fn a_refused_secret_read_on_a_connected_repository_passes_with_a_note() {
        let log = crate::testutil::RequestLog::default();
        let ctx = mock_ctx(secrets_refused(log.clone()));
        let result =
            check_credentials(&ctx, &[repo_connected(ready_status(), 3, false)], None).await;
        assert_eq!(
            log.lock().unwrap().as_slice(),
            ["GET /api/v1/namespaces/media/secrets/creds"],
            "one presence read per referenced Secret"
        );
        assert!(matches!(result.outcome, Outcome::Pass), "{result:?}");
        assert_eq!(result.denied, vec![secrets_denial()]);
        let note = result.note.expect("a covered denial carries a note");
        assert!(
            note.starts_with("Secret media/creds is not readable by you"),
            "{note}"
        );
        assert!(!note.contains("Status {"), "{note}");
    }

    /// The same refusal on a repository the controller has not connected to
    /// proves nothing: NotPermitted, in plain words.
    #[tokio::test]
    async fn a_refused_secret_read_on_an_unconnected_repository_is_not_permitted() {
        let ctx = mock_ctx(secrets_refused(crate::testutil::RequestLog::default()));
        let mut pending = ready_status();
        pending["phase"] = "Pending".into();
        let result = check_credentials(&ctx, &[repo_connected(pending, 3, false)], None).await;
        let Outcome::NotPermitted(denied) = &result.outcome else {
            panic!("no evidence must be NotPermitted: {result:?}");
        };
        assert_eq!(denied, &[secrets_denial()]);
        assert_eq!(
            result.note.as_deref(),
            Some("Secret media/creds was not checked")
        );
        let json = serde_json::to_string(&result).unwrap();
        assert!(!json.contains("Status {"), "{json}");
    }

    /// #798, the webhook half: the dry-run create is refused.
    #[tokio::test]
    async fn a_refused_dry_run_create_is_not_permitted() {
        let log = crate::testutil::RequestLog::default();
        let client = crate::testutil::mock_client(log.clone(), |method, _path| {
            assert_eq!(method, http::Method::POST, "the probe is one create");
            crate::testutil::forbidden_status(
                "snapshotpolicies.kopiur.home-operations.com is forbidden: User \
                 \"kopiur-ui-anonymous\" cannot create resource \"snapshotpolicies\"",
            )
        });
        let outcome = check_webhook_admission(&mock_ctx(client), true).await;
        let Outcome::NotPermitted(denied) = outcome else {
            panic!("a refused probe must be NotPermitted: {outcome:?}");
        };
        assert_eq!(
            denied,
            vec![Denial::new(
                "create",
                "snapshotpolicies",
                Some("kopiur-system")
            )]
        );
        let sent = log.lock().unwrap().join("\n");
        assert!(
            sent.contains("/namespaces/kopiur-system/snapshotpolicies"),
            "{sent}"
        );
        assert!(
            sent.contains("dryRun=All"),
            "the probe must never persist: {sent}"
        );
    }

    /// The ratchet for #798: no check marks a denial in its words, so no
    /// renderer can be tempted to look for one. Every non-test line of Rust in
    /// the workspace is free of the old marker.
    #[test]
    fn no_rust_source_carries_the_old_permission_marker() {
        fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read a source directory") {
                let path = entry.expect("read a directory entry").path();
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();
                if path.is_dir() {
                    // Build output, the SPA's dependencies, and test-only trees.
                    if !matches!(name, "target" | "node_modules" | "tests") {
                        rust_files(&path, out);
                    }
                } else if name.ends_with(".rs") && name != "tests.rs" {
                    out.push(path);
                }
            }
        }
        // Spelled in two halves so this test is not its own offender.
        let marker = format!("({})", "RBAC");
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates/ops has a parent");
        let mut files = Vec::new();
        rust_files(crates, &mut files);
        assert!(
            files.len() > 50,
            "the walk found the workspace: {}",
            files.len()
        );
        let mut offenders = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(&file).expect("read a source file");
            // Everything from the test module on is test code.
            let shipped = text.split("#[cfg(test)]\nmod ").next().unwrap_or_default();
            if shipped.contains(&marker) {
                offenders.push(file.display().to_string());
            }
        }
        assert!(
            offenders.is_empty(),
            "a permission denial is `Outcome::NotPermitted` with a typed `Denial`, never a \
             marker in a message. Offenders: {offenders:?}"
        );
    }

    #[test]
    fn an_undecodable_kind_escalates_a_clean_check_to_fail() {
        // A kind nobody could decode is not a kind anybody verified.
        let mut w = work(vec![], vec![]);
        w.degraded.push(degraded_for(
            "list",
            "snapshots",
            None,
            &kube::Error::SerdeError(
                serde_json::from_str::<SnapshotPhase>("not-json").expect_err("decode error"),
            ),
        ));
        let result = merged(
            check_stuck(&w, std::time::Duration::from_secs(3600), now()),
            &w,
        );
        let (what, _, fix) = fail_parts(&result.outcome);
        assert!(what.contains("cannot decode the snapshots"), "{what}");
        assert!(fix.contains("upgrade the plugin"), "{fix}");
    }

    #[test]
    fn a_fail_severity_gate_outranks_a_warn_one_whatever_the_condition_order() {
        // `status.conditions` is an arbitrarily-ordered array: position must
        // not decide the verdict.
        let readonly = condition(
            kopiur_api::consts::REPOSITORY_WRITABLE_CONDITION,
            "False",
            kopiur_api::consts::REPOSITORY_READ_ONLY_REASON,
            "repository nas is ReadOnly",
        );
        for conditions in [
            vec![readonly.clone(), mover_blocked_condition()],
            vec![mover_blocked_condition(), readonly],
        ] {
            let s = snap_at("Pending", 1, conditions);
            let kind = snapshot_stuck(&s, now(), hour()).expect("blocked");
            assert_eq!(kind.severity(), GateSeverity::Fail, "{kind:?}");
            assert!(
                kind.detail("1h").contains("MoverPermitted=False"),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_failing_repository_still_lists_its_warn_level_findings() {
        let unready = repo_with(
            "Degraded",
            vec![condition(
                "Ready",
                "False",
                "ConnectFailed",
                "credentials rejected",
            )],
        );
        let mut skewed = repo_with(
            "Ready",
            vec![condition(
                kopiur_api::consts::MASS_DELETION_HELD_CONDITION,
                "True",
                "SomeFutureHold",
                "held for a reason from the future",
            )],
        );
        skewed.name = "archive".into();
        let (what, ..) = fail_parts(&check_repos_ready(&[unready, skewed]));
        assert!(what.contains("credentials rejected"), "{what}");
        assert!(
            what.contains("SomeFutureHold"),
            "a Fail must not swallow the warn-level lines: {what}"
        );
    }

    #[test]
    fn every_doctor_check_has_a_distinct_title() {
        let checks = [
            DoctorCheck::CrdsInstalled,
            DoctorCheck::ControllerRunning,
            DoctorCheck::WebhookRunning,
            DoctorCheck::WebhookAdmits,
            DoctorCheck::RepositoriesReady,
            DoctorCheck::CredentialsPresent,
            DoctorCheck::NoStuckWork,
            DoctorCheck::RecentFailures,
            DoctorCheck::RecentWarnings,
        ];
        let titles: std::collections::BTreeSet<&str> = checks.iter().map(|c| c.title()).collect();
        assert_eq!(titles.len(), checks.len(), "doctor runs 9 distinct checks");
    }

    #[test]
    fn a_namespace_scoped_deployment_lookup_says_where_it_looked() {
        let selector = "app.kubernetes.io/name=kopiur,app.kubernetes.io/component=controller";
        // Scoped: the reader is told the search was namespace-local, so a
        // controller running elsewhere is an obvious next thing to check.
        assert_eq!(
            deployment_not_found("controller", Some("kopiur-system"), selector),
            format!("no controller Deployment found in namespace kopiur-system (label {selector})")
        );
        // Cluster-wide (what the CLI passes): wording unchanged.
        assert_eq!(
            deployment_not_found("webhook", None, selector),
            format!("no webhook Deployment found (label {selector})")
        );
    }
}
