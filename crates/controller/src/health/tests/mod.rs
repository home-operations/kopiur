use super::*;

// The parent module's dependencies, which `use super::*` reached before the
// split into per-responsibility submodules.
use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use kopiur_api::RepositoryPhase;
use kopiur_api::repository::{ProbeOnFailure, RepositoryHealthStatus, StorageStats};

use crate::consts::{
    BACKEND_REACHABLE_CONDITION, BACKEND_REACHABLE_REASON, BACKEND_UNREACHABLE_REASON,
    BOOTSTRAP_DEADLINE_EXCEEDED_REASON, CHECK_BACKEND_ACTION, INDEX_BLOB_HEALTH_CONDITION,
    PROBE_DEADLINE_EXCEEDED_REASON, RAISE_BOOTSTRAP_DEADLINE_ACTION,
    REPOSITORY_BOOTSTRAPPED_CONDITION, REPOSITORY_VANISHED_REASON, VERIFY_BACKEND_ACTION,
};

fn cond(status: &str) -> Condition {
    Condition {
        type_: INDEX_BLOB_HEALTH_CONDITION.to_string(),
        status: status.to_string(),
        reason: "x".to_string(),
        message: "x".to_string(),
        last_transition_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::now(),
        ),
        observed_generation: None,
    }
}

// ---- Part B: health_probe_due ------------------------------------------

fn t(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(secs, 0).unwrap()
}

// ---- Part B: probe failure debounce + classification -------------------

fn reachable_cond(status: &str, reason: &str) -> Condition {
    Condition {
        type_: BACKEND_REACHABLE_CONDITION.to_string(),
        status: status.to_string(),
        reason: reason.to_string(),
        message: "x".to_string(),
        last_transition_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::now(),
        ),
        observed_generation: None,
    }
}

fn health_with_failures(n: i64) -> RepositoryHealthStatus {
    RepositoryHealthStatus {
        last_probe_at: Some(t(0).to_rfc3339()),
        last_healthy_at: Some(t(0).to_rfc3339()),
        consecutive_probe_failures: Some(n),
        first_failure_at: Some(t(0).to_rfc3339()),
        probe_attempt_at: None,
        last_failed_connect: None,
        last_early_connect_at: None,
    }
}

mod breaker_lifecycle;
mod breaker_verdict;
mod create_gate;
mod failure_classification;
mod index_blob_recount;
mod maintenance_gate;
mod probe_failure;
mod probe_scheduling;
mod storage_warning;
mod success_fold;
