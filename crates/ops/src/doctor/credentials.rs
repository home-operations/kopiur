//! Credential Secrets: which Secrets each repository's movers need, probing
//! them, and the credentials verdict.

use std::collections::BTreeSet;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Secret;
use kopiur_api::common::RepositoryKind;
use kopiur_api::creds::{CredsSecretRef, mover_creds_secret_refs};
use kube::api::{Api, ListParams};

use super::{
    CheckResult, ConnectEvidence, Denial, DoctorCheck, FindingSeverity, FindingTarget,
    ObjectFinding, Outcome, RepoSummary, SUMMARY_CAP, SecretRole, connect_evidence,
    connect_namespace, dedup_denials, is_forbidden, join_capped, secret_evidence, secret_namespace,
};
use crate::ctx::OpsCtx;
use crate::error::short_kube_error;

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
    /// The referencing repository.
    pub repository: FindingTarget,
    /// The Secret's namespace; `None` when the reference resolves to none.
    pub namespace: Option<String>,
    /// The Secret's name.
    pub name: String,
    /// What the read found.
    pub probe: SecretProbe,
    /// What the repository's status proves about **this** Secret
    /// ([`secret_evidence`]).
    pub evidence: ConnectEvidence,
    /// What to do when it is missing ([`missing_secret_fix`]).
    pub fix: &'static str,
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

/// The fix for a missing Secret that the operator could also copy.
pub const CREATE_SECRET_FIX: &str =
    "create the Secret in the named namespace (or enable credentialProjection)";

/// The fix where nothing is ever copied: a namespaced `Repository` behind a kopia
/// server.
pub const CREATE_LOGIN_SECRET_FIX: &str = "create the Secret in the repository's own namespace: a Repository behind a kopia server \
     reads it only there";

/// **Pure.** What to do about a Secret `repo` is missing.
pub fn missing_secret_fix(repo: &RepoSummary) -> &'static str {
    match (repo.kind, repo.backend.kopia_server()) {
        (RepositoryKind::Repository, Some(_)) => CREATE_LOGIN_SECRET_FIX,
        (RepositoryKind::Repository, None) | (RepositoryKind::ClusterRepository, _) => {
            CREATE_SECRET_FIX
        }
    }
}

/// **Pure.** The check's one fix: that of every missing Secret, each once.
fn combined_fix(missing: &[&CredentialRow]) -> String {
    let distinct: BTreeSet<&str> = missing.iter().map(|row| row.fix).collect();
    distinct.into_iter().collect::<Vec<_>>().join("; or ")
}

/// **Pure.** What is wrong with a missing Secret, without the repository's name.
fn missing_secret_message(row: &CredentialRow) -> String {
    match &row.namespace {
        Some(_) => format!("secret {} not found", row.secret()),
        None => format!(
            "secret {:?} has no namespace (set one on the ClusterRepository's reference)",
            row.name
        ),
    }
}

/// **Pure.** One finding per Secret that is missing or could not be read, on
/// the repository that needs it. A refused read is a denial, not a finding.
fn credential_findings(rows: &[CredentialRow]) -> Vec<ObjectFinding> {
    rows.iter()
        .filter_map(|row| match &row.probe {
            SecretProbe::Missing => {
                let message = missing_secret_message(row);
                let mut finding = row.repository.finding(FindingSeverity::Fail, message);
                finding.fix = Some(row.fix.into());
                Some(finding)
            }
            SecretProbe::Unreadable(error) => Some(row.repository.finding(
                FindingSeverity::Warn,
                format!("could not read secret {}: {error}", row.secret()),
            )),
            SecretProbe::Present | SecretProbe::Denied => None,
        })
        .collect()
}

/// **Pure.** The note on a `Pass` whose Secrets the caller could not read but
/// the controller connected with.
pub(super) fn covered_note(covered: &[&CredentialRow]) -> String {
    match covered {
        [row] => {
            let since = match row.evidence {
                ConnectEvidence::Connected {
                    ready_since: Some(at),
                } => format!(
                    " ({} Ready since {})",
                    row.repository.label(),
                    at.to_rfc3339()
                ),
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
        let lines: Vec<String> = missing
            .iter()
            .map(|row| {
                format!(
                    "{}: {}",
                    row.repository.label(),
                    missing_secret_message(row)
                )
            })
            .collect();
        let outcome = Outcome::Fail {
            what: format!(
                "{} missing credential Secret(s): {}",
                lines.len(),
                join_capped(&lines, SUMMARY_CAP)
            ),
            why: "every run against that repository fails without it".into(),
            fix: combined_fix(&missing),
        };
        return CheckResult::with_denials(check, outcome, credential_findings(rows), denied);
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
            join_capped(&unreadable, SUMMARY_CAP)
        ));
        return CheckResult::with_denials(check, outcome, credential_findings(rows), denied);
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
                join_capped(secrets, SUMMARY_CAP)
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
        other_objects: Vec::new(),
        denied: dedup_denials(denied),
        note: Some(covered_note(&denied_rows)),
    }
}

/// Read one credential Secret. Presence is all the check needs.
pub(super) async fn probe_secret(ctx: &OpsCtx, namespace: &str, name: &str) -> SecretProbe {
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
    // Without a password reference the spec itself is broken, which the
    // repository's own `Ready` condition reports.
    let refs = match (repo.backend.kopia_server(), &repo.encryption) {
        (None, Some(encryption)) => mover_creds_secret_refs(&repo.backend, encryption, None),
        (Some(_), _) | (None, None) => repo
            .password_secret_ref()
            .map(|password| CredsSecretRef {
                name: password.name.clone(),
                namespace: password.namespace.clone(),
            })
            .into_iter()
            .collect(),
    };
    refs.into_iter()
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
pub(super) async fn operator_namespace(
    ctx: &OpsCtx,
    known: Option<&str>,
    repos: &[RepoSummary],
) -> Option<String> {
    if let Some(ns) = known {
        return Some(ns.to_string());
    }
    let needed = repos.iter().any(|repo| {
        repo.kind == RepositoryKind::ClusterRepository
            && repo
                .password_secret_ref()
                .is_some_and(|p| p.namespace.is_none())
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

pub(super) async fn check_credentials(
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
                repository: repo.target(),
                namespace: target.namespace,
                name: target.name,
                probe,
                evidence: target.evidence,
                fix: missing_secret_fix(repo),
            });
        }
    }
    credentials_outcome(&rows)
}
