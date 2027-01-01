//! Repository readiness: the flattened [`RepoSummary`] both repository kinds
//! reduce to, connect/Secret evidence, and the repositories-ready verdict.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{PhaseLabel, RepositoryKind, SecretKeyRef, repo_key};
use kopiur_api::gates::{GateScope, GateSeverity};
use kopiur_api::repository::AnyRepository;
use kopiur_api::{ClusterRepository, Repository};
use kube::api::{Api, ListParams};

use super::{
    FindingSeverity, FindingTarget, GateHit, ObjectFinding, Outcome, SUMMARY_CAP,
    UPGRADE_PLUGIN_FIX, degraded_for, describe_gate, describe_unregistered_gate, first_gate,
    join_capped,
};
use crate::conditions::transition_time;
use crate::ctx::OpsCtx;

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
    /// `spec.encryption`, for the same reason; absent behind a kopia server.
    pub encryption: Option<kopiur_api::common::Encryption>,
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
    let password_ns = repo
        .password_secret_ref()
        .and_then(|p| p.namespace.as_deref());
    let loaded = match repo.kind {
        RepositoryKind::Repository if repo.backend.connects_in_process() => {
            password_ns.or(repo.namespace.as_deref())
        }
        RepositoryKind::Repository => repo.namespace.as_deref(),
        RepositoryKind::ClusterRepository => password_ns.or(operator_namespace),
    };
    loaded.map(str::to_string)
}

/// **Pure.** The namespace doctor looks for one credential Secret in.
///
/// A namespaced `Repository`'s references default to its own namespace. Behind a
/// kopia server they are always there, whatever namespace the reference gives: its
/// movers load the Secret of that name from beside them, and `--local` does the
/// same ([`RepoHandle::credential_refs`](crate::browse::resolve::RepoHandle::credential_refs)). A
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
        (RepositoryKind::Repository, SecretRole::Password | SecretRole::BackendAuth)
            if repo.backend.kopia_server().is_some() =>
        {
            repo.namespace.as_deref()
        }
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
    /// The Secret holding the password kopia opens this repository with: the
    /// repository password for direct storage, the login's for a kopia server.
    /// `None` when the spec names none.
    pub fn password_secret_ref(&self) -> Option<&SecretKeyRef> {
        kopiur_api::creds::password_ref(&self.backend, self.encryption.as_ref())
    }

    /// `Repository/<ns>/<name>` or `ClusterRepository/<name>` — the identity
    /// used in every message about this repo, rendered by the api's
    /// [`repo_key`] itself, so a finding names the
    /// repository unambiguously (and the same way the console does) even when
    /// two namespaces each have a `nas`.
    pub(super) fn label(&self) -> String {
        let rref = kopiur_api::common::RepositoryRef {
            kind: self.kind,
            name: self.name.clone(),
            namespace: None,
        };
        repo_key(&rref, self.namespace.as_deref().unwrap_or_default())
    }

    pub(super) fn target(&self) -> FindingTarget {
        FindingTarget {
            kind: self.kind.into(),
            namespace: self.namespace.clone(),
            name: self.name.clone(),
        }
    }
}

pub(super) fn ready_message(conditions: &[Condition]) -> Option<String> {
    conditions
        .iter()
        .find(|c| c.type_ == kopiur_api::consts::READY_CONDITION)
        .map(|c| c.message.clone())
}

/// Summarize a `Repository` or `ClusterRepository` (anything that converts
/// into an [`AnyRepository`]). Pure (so the gate arm of [`check_repos_ready`]
/// is unit-testable from a JSON fixture).
pub(super) fn summarize_repository<'a>(r: impl Into<AnyRepository<'a>>) -> RepoSummary {
    let r = r.into();
    let conditions = r.conditions().to_vec();
    RepoSummary {
        kind: r.kind(),
        name: r.name_any(),
        namespace: r.namespace().map(str::to_string),
        phase: r.phase().map(|p| p.label().to_string()),
        ready_message: ready_message(&conditions),
        conditions,
        backend: r.spec_backend().clone(),
        encryption: r.encryption().cloned(),
        connect: ConnectRecord {
            generation: r.meta().generation,
            observed_generation: r.observed_generation(),
            resolved_credential_version: r.resolved_credential_version().map(str::to_string),
            suspended: r.suspend(),
        },
    }
}

/// Every `Repository` in scope plus every `ClusterRepository`, summarized. The
/// listing failing is an [`Outcome`] (not permitted, or a warning), not a hard
/// error: a kubeconfig that cannot list repositories still deserves the rest of
/// doctor.
pub async fn list_repos(ctx: &OpsCtx) -> Result<Vec<RepoSummary>, Outcome> {
    let api: Api<Repository> = ctx.scoped_api();
    let namespace = ctx.scope.namespace();
    let mut repos: Vec<RepoSummary> = match api.list(&ListParams::default()).await {
        Ok(listed) => listed.items.iter().map(summarize_repository).collect(),
        Err(e) => return Err(degraded_for("list", "repositories", namespace, &e)),
    };
    let api: Api<ClusterRepository> = Api::all(ctx.client.clone());
    match api.list(&ListParams::default()).await {
        Ok(listed) => repos.extend(listed.items.iter().map(summarize_repository)),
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
            // The line takes the tripping row's severity (X-15): an unknown
            // reason on a Fail row's polarity lands in `fails`, exactly as the
            // console reports it; on a Warn row, in `warns`. Either way the
            // upgrade hint is inlined rather than left to a `fix:` line: the
            // outcome's own fix (a Warn has none; a Fail's is about condition
            // messages) does not say what to do about version skew. The
            // stuck-work path says the same thing in `StuckKind::fix`, so it is
            // not repeated in the shared describer.
            Some(GateHit::Unregistered(row, cond)) => {
                let detail = describe_unregistered_gate(cond);
                let line = format!("{}: {detail} — {UPGRADE_PLUGIN_FIX}", r.label());
                match row.severity {
                    GateSeverity::Fail => fails.push(line),
                    GateSeverity::Warn => warns.push(line),
                }
                let mut finding = target.finding(row.severity.into(), detail);
                finding.fix = Some(UPGRADE_PLUGIN_FIX.into());
                finding.at = transition_time(cond);
                objects.push(finding);
            }
            None => {}
        }
    }
    // One repository can have two findings, so count repositories, not lines.
    let named = |severity: FindingSeverity| {
        let distinct: BTreeSet<String> = objects
            .iter()
            .filter(|o| o.severity == severity)
            .map(ObjectFinding::label)
            .collect();
        match distinct.len() {
            1 => "1 repository".to_string(),
            n => format!("{n} repositories"),
        }
    };
    if !fails.is_empty() {
        // The warn-level findings are still listed — a Fail elsewhere must not
        // swallow the ReadOnly/unknown-reason lines a reader needs to see.
        let failing = named(FindingSeverity::Fail);
        fails.extend(warns);
        let outcome = Outcome::Fail {
            what: format!(
                "{failing} not Ready or blocked: {}",
                join_capped(&fails, SUMMARY_CAP)
            ),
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
        let what = format!(
            "{} with a warning: {}",
            named(FindingSeverity::Warn),
            join_capped(&warns, SUMMARY_CAP)
        );
        (Outcome::Warn(what), objects)
    }
}
