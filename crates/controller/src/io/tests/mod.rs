use super::events::{
    EVENT_NOTE_MAX_BYTES, TRUNCATION_MARKER, backend_failure_event, truncate_for_note,
};

use super::maintenance::is_managed_by;

use super::*;

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, OwnerReference, Time};

use kopiur_api::Maintenance;

use kopiur_api::backend::Backend;

use kopiur_api::common::{Encryption, RepositoryKind, RepositoryRef};

use kopiur_api::maintenance::{
    MaintenanceSpec, Ownership, RepositoryMaintenanceSpec, default_maintenance_schedule,
};

use kopiur_kopia::KopiaErrorClass;

use crate::consts::{
    API_VERSION, BOOTSTRAP_JOB_FAILED_REASON, CHECK_BACKEND_ACTION, CHECK_CREDENTIALS_ACTION,
    CHECK_PERMISSIONS_ACTION, PRIVILEGED_MOVERS_ANNOTATION, REPOSITORY_NOT_INITIALIZED_REASON,
};

use kopiur_api::backend::FilesystemBackend;

use kopiur_api::common::SecretKeyRef;

/// A representative operator UID for the pure-function tests. Deliberately
/// NOT the old hardcoded 65534, so the assertions prove the UID is now
/// interpolated from the argument rather than baked into the message.
const TEST_UID: u32 = 65532;

fn ref_of(kind: RepositoryKind, name: &str, namespace: Option<&str>) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: name.into(),
        namespace: namespace.map(str::to_string),
    }
}

// --- managed Maintenance projection (ADR §3.7, default-on) ---------------

fn dummy_owner(kind: &str, name: &str) -> OwnerReference {
    OwnerReference {
        api_version: API_VERSION.into(),
        kind: kind.into(),
        name: name.into(),
        uid: "uid-1".into(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    }
}

// --- inherited_security_context_from_pods: the pure pick/extract core of
// `inheritSecurityContextFrom` (named-vs-first container, prefer-Running, errors). ---

#[cfg(test)]
fn pod_with(
    phase: Option<&str>,
    containers: &[(&str, Option<i64>)], // (name, container runAsUser)
    pod_fs_group: Option<i64>,          // pod-level fsGroup, if any
) -> k8s_openapi::api::core::v1::Pod {
    use k8s_openapi::api::core::v1::{
        Container, Pod, PodSecurityContext, PodSpec, PodStatus, SecurityContext,
    };
    Pod {
        spec: Some(PodSpec {
            containers: containers
                .iter()
                .map(|(name, uid)| Container {
                    name: (*name).to_string(),
                    security_context: uid.map(|u| SecurityContext {
                        run_as_user: Some(u),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .collect(),
            security_context: pod_fs_group.map(|g| PodSecurityContext {
                fs_group: Some(g),
                ..Default::default()
            }),
            ..Default::default()
        }),
        status: phase.map(|p| PodStatus {
            phase: Some(p.to_string()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The restore reconciler's production source, every file of its module tree
/// concatenated in [`crate::restore::PRODUCTION_SOURCES`] order (pre-launch gate
/// chain first), for the source-text guards that scan it.
fn restore_production_src() -> String {
    production_src(crate::restore::PRODUCTION_SOURCES)
}

/// The snapshot reconciler's production source, every file of its module tree
/// concatenated in [`crate::snapshot::PRODUCTION_SOURCES`] order (launch
/// pipeline first, in pass order), for the source-text guards that scan it.
fn snapshot_production_src() -> String {
    production_src(crate::snapshot::PRODUCTION_SOURCES)
}

fn production_src(sources: &[(&str, &str)]) -> String {
    sources
        .iter()
        .map(|(_, src)| *src)
        .collect::<Vec<_>>()
        .join("\n")
}

// --- bootstrap_outcome: the (result, job state) pair classifies into an
// exhaustive outcome whose success arm OWNS the result — the old code asserted
// the "non-failure implies readable result" invariant with `.expect()`, which a
// future refactor could silently break into a panic. ---

mod bootstrap_outcomes;

// --- mover_job_terminal + the deadline-kill classification (#414) and the
// failure-route table (#415): the Job `Failed` condition's `reason` is finally
// read, so "connect slower than activeDeadlineSeconds" stops masquerading as
// "backend down / bad credentials", and route precedence is decided in one
// tested place instead of two hand-copied `if` chains. ---

mod job_terminal_and_routes;

// --- reconcile_failure_event: every reconcile `Error` variant maps to a
// Warning Event with a stable machine-readable reason, a remediation action,
// and a what/why/fix note. The match is exhaustive (no `_ =>`), so these
// tests pin the full reason/action table — a new Error variant shows up here.

mod reconcile_failure_events;

// --- bounded failure-Event publishing (apiserver-outage EMFILE fix): the
// error-policy publish used to be an UNBOUNDED fire-and-forget spawn per failed
// reconcile. During an outage every reconcile fails at once, so the spawns —
// each opening a socket to the dead apiserver — were one of the fd-exhaustion
// amplifiers. The helper bounds in-flight COUNT (permits; drop, never queue)
// and per-publish HOLD TIME (timeout), because a half-alive apiserver answers
// 429/500/503 (which still publish) — the permit bound is load-bearing even
// with the transport-error suppression in place. ---
mod bounded_failure_publish;

// --- `inheritSecurityContextFrom.snapshot`: the recorded identity IS the inherited layer ---

mod resolved_from_recorded_meta;

// --- #194: the pre-launch clear must not trust the reconcile-start store copy ---

mod stale_work_condition_clear;

mod backend_failure_events;
mod bootstrap_failures;
mod child_rejected;
mod child_rejected_wrapper;
mod conditions;
mod gate_writers;
mod inherit_hold;
mod maintenance_coverage;
mod managed_maintenance;
mod merge_noop;
mod mover_identity;
mod pins_identity;
mod placement_parity;
mod privilege_messages;
mod pvc_consumer;
mod read_only_mounts;
mod repo_lookup_and_creds;
mod security_context_inherit;
mod status_patches;
mod stream_opt_in;
mod work_gate_parks;
