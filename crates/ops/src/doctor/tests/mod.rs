use super::warnings::{WarningSeen, recent_warnings, warnings_note, warnings_result};
use super::*;

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use k8s_openapi::api::events::v1::Event;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::PhaseLabel;
use kopiur_api::gates::{GateScope, GateSeverity};
use kopiur_api::{
    ClusterRepository, Repository, Restore, RestorePhase, Snapshot, SnapshotPhase, SnapshotPolicy,
    SnapshotSchedule,
};
use kube::core::CustomResourceExt as KubeCustomResourceExt;

use crate::ctx::{OpsCtx, Scope};
use crate::error::short_kube_error;

fn report(outcomes: Vec<Outcome>) -> DoctorReport {
    DoctorReport {
        checks: outcomes
            .into_iter()
            .map(|outcome| CheckResult::new(DoctorCheck::CrdsInstalled, outcome))
            .collect(),
    }
}

fn params_for(checks: Option<BTreeSet<DoctorCheck>>) -> DoctorParams {
    DoctorParams {
        stuck_threshold: std::time::Duration::from_secs(3600),
        failure_lookback: std::time::Duration::from_secs(86_400),
        operator_namespace: Some("kopiur-system".to_string()),
        checks,
        event_text: str::to_string,
    }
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

// --- credentials-present ---------------------------------------------------

fn ready_since() -> DateTime<Utc> {
    "2026-06-11T11:00:00Z".parse().expect("fixed instant")
}

fn covered() -> ConnectEvidence {
    ConnectEvidence::Connected {
        ready_since: Some(ready_since()),
    }
}

fn secrets_denial() -> Denial {
    Denial::new("get", "secrets", Some("media"))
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

// --- fixtures ------------------------------------------------------------

const NOW: &str = "2026-06-11T12:00:00Z";

fn now() -> DateTime<Utc> {
    NOW.parse().expect("fixed clock")
}

fn ago(minutes: i64) -> String {
    (now() - chrono::Duration::minutes(minutes)).to_rfc3339()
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

/// A Restore created `age_minutes` ago, at `phase`, with `conditions`.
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
        ..Work::default()
    }
}

fn fail_parts(outcome: &Outcome) -> (String, String, String) {
    match outcome {
        Outcome::Fail { what, why, fix } => (what.clone(), why.clone(), fix.clone()),
        other => panic!("expected Fail, got {other:?}"),
    }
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

// --- per-kind list degradation ------------------------------------------

fn forbidden(resource: &str) -> Outcome {
    degraded_for("list", resource, None, &forbidden_error())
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
    summarize_repository(&repo)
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

mod check_selection;
mod credentials;
mod findings;
mod held_work;
mod kopia_server;
mod list_degradation;
mod mock_apiserver;
mod outside_sources;
mod permissions;
mod policies_and_repositories;
mod recent_failures;
mod replications;
mod run_outcomes;
mod stuck_work;
mod waiting;
mod work_kinds;
