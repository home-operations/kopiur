use super::*;
use kopiur_api::common::ObjectRef;
use kopiur_api::restore::{FromPolicy, IdentitySource};

use kopiur_api::common::ResolvedIdentity;

// --- recorded_inherit_verdict: the SecurityContextInherited text for snapshot inherit ---

use kopiur_api::recorded::RecordedSrc;

// --- #443: the fanned-out populator's per-claim decisions -------------------

use kopiur_api::{RestoreClaimPhase, RestoreClaimStatus};
use std::collections::BTreeMap;
mod cache_claims;
mod claim_decisions;
mod claim_repository_pin;
mod claim_retry;
mod creds_reap;
mod derived_path;
mod direct_retry;
mod golden_direct;
mod handover;
mod handshake_and_wait;
mod job_naming;
mod job_rejected_pass;
mod launch_rejection;
mod legacy_adoption;
mod legacy_claim_adoption;
mod legacy_retry_delete;
mod mirror_aggregate;
mod no_snapshot_and_wait_anchor;
mod outage_retry;
mod pinned_decision;
mod pool_reservation;
mod production_sources;
mod readiness_gate;
mod ready_conditions;
mod recorded_names;
mod recorded_repository;
mod recorded_source;
mod recorded_verdict;
mod repository_volume_and_artifacts;
mod restore_flags;
mod retry_edge_cases;
mod server_missing_snapshot;
mod single_claim_mirror;
mod stream_identity;
mod suspension_holds;
fn identity() -> RestoreSource {
    RestoreSource::Identity(IdentitySource {
        username: "u".into(),
        hostname: "h".into(),
        source_path: None,
        snapshot_id: None,
        as_of: None,
        offset: None,
    })
}

fn resolved_with(
    resolution: Option<ResolutionOutcome>,
    kopia_snapshot_id: Option<&str>,
) -> ResolvedRestore {
    ResolvedRestore {
        resolution,
        kopia_snapshot_id: kopia_snapshot_id.map(str::to_string),
        ..Default::default()
    }
}

/// A claim record in `phase`/`reason`, for the pure tables below.
fn claim_record(
    phase: Option<kopiur_api::RestoreClaimPhase>,
    reason: Option<&str>,
) -> kopiur_api::RestoreClaimStatus {
    kopiur_api::RestoreClaimStatus {
        uid: Some("u1".into()),
        phase,
        reason: reason.map(str::to_string),
        ..Default::default()
    }
}

// --- the single-claim TOP-LEVEL mirror (#443 CI regression) -------------
//
// The overwhelmingly common populator is a one-PVC app, and for it the `Restore`
// simply IS that claim. `docs/src/content/docs/restores.mdx` promises the deploy-or-restore
// decision is pinned to `status.resolved`, and `kubectl kopiur restore`/`status`
// read exactly that field — moving the pin under `status.claims.<pvc>.resolved`
// broke both, plus four e2e regressions.

/// A claims map holding exactly `records`, keyed in insertion order.
fn claims_of(
    records: &[(&str, kopiur_api::RestoreClaimStatus)],
) -> std::collections::BTreeMap<String, kopiur_api::RestoreClaimStatus> {
    records
        .iter()
        .map(|(name, record)| ((*name).to_string(), record.clone()))
        .collect()
}

/// One claim record, for the mirror tables.
fn mirror_record(
    phase: kopiur_api::RestoreClaimPhase,
    reason: &str,
    message: &str,
    resolved: Option<ResolutionOutcome>,
) -> kopiur_api::RestoreClaimStatus {
    kopiur_api::RestoreClaimStatus {
        uid: Some("u1".into()),
        phase: Some(phase),
        reason: Some(reason.to_string()),
        message: Some(message.to_string()),
        resolved: resolved.map(|o| resolved_with(Some(o), None)),
        ..Default::default()
    }
}

/// One condition off a status body.
fn condition_of(status: &serde_json::Value, type_: &str) -> Option<serde_json::Value> {
    status["conditions"]
        .as_array()?
        .iter()
        .find(|c| c["type"] == type_)
        .cloned()
}

/// The status body a fan-out pass writes for exactly these claims.
fn mirrored_status(
    claims: &std::collections::BTreeMap<String, kopiur_api::RestoreClaimStatus>,
) -> serde_json::Value {
    let restore = restore_with_anchor(None);
    fanout_status(
        &restore,
        &existing_conditions(&restore),
        &std::collections::BTreeMap::new(),
        claims,
        &[],
    )
}

/// A minimal Restore with `generation: 3` and one pre-existing condition,
/// parsed the cluster's way (JSON → typed).
fn restore_with_condition(type_: &str, status: &str) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "r", "namespace": "ns", "generation": 3 },
        "spec": {
            "source": { "snapshotRef": { "name": "b" } },
            "target": { "pvcRef": { "name": "t" } }
        },
        "status": { "conditions": [{
            "type": type_, "status": status, "reason": "X", "message": "m",
            "lastTransitionTime": "2026-01-01T00:00:00Z"
        }] }
    }))
    .expect("valid Restore")
}

fn pvc(value: serde_json::Value) -> k8s_openapi::api::core::v1::PersistentVolumeClaim {
    serde_json::from_value(value).unwrap()
}

/// A `Restore` carrying `status.waitStartedAt` (or not).
fn restore_with_anchor(wait_started_at: Option<&str>) -> Restore {
    let mut status = serde_json::json!({ "phase": "Pending" });
    if let Some(at) = wait_started_at {
        status["waitStartedAt"] = serde_json::Value::String(at.to_string());
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "r", "namespace": "ns", "generation": 1 },
        "spec": {
            "source": { "fromPolicy": { "name": "cfg" } },
            "target": { "populator": {} }
        },
        "status": status
    }))
    .expect("valid Restore")
}

/// A claim record with just a phase + reason — the shape the aggregate reads.
fn claim(phase: Option<RestoreClaimPhase>, reason: Option<&str>) -> RestoreClaimStatus {
    RestoreClaimStatus {
        uid: Some("u".into()),
        phase,
        reason: reason.map(str::to_string),
        ..Default::default()
    }
}

fn claims(entries: &[(&str, RestoreClaimStatus)]) -> BTreeMap<String, RestoreClaimStatus> {
    entries
        .iter()
        .map(|(n, r)| ((*n).to_string(), r.clone()))
        .collect()
}

fn claimant(uid: &str) -> k8s_openapi::api::core::v1::PersistentVolumeClaim {
    serde_json::from_value(serde_json::json!({
        "metadata": { "name": "data", "namespace": "ns", "uid": uid },
        "spec": {},
    }))
    .expect("pvc parses")
}

fn at(ts: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .expect("rfc3339")
        .with_timezone(&chrono::Utc)
}

// --- #813: retrying after a repository outage --------------------------------

fn outage_block(op: kopiur_mover::error::KopiaOp) -> kopiur_api::common::FailureBlock {
    kopiur_api::common::FailureBlock {
        kopia_error_class: kopiur_kopia::KopiaErrorClass::RepositoryUnavailable
            .as_str()
            .to_string(),
        message: "connection refused".into(),
        stderr_tail: None,
        exit_code: Some(1),
        retry_recommended: true,
        op: Some(op.as_str().to_string()),
    }
}

fn retry_limits(
    max_attempts: Option<u32>,
    within_secs: Option<u64>,
) -> kopiur_api::RepositoryOutagePolicy {
    kopiur_api::RepositoryOutagePolicy::Retry(kopiur_api::ResolvedRepositoryRetry {
        max_attempts,
        within: within_secs.map(std::time::Duration::from_secs),
        initial: std::time::Duration::from_secs(30),
        max: std::time::Duration::from_secs(600),
    })
}
