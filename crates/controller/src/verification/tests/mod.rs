use super::*;
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;

use kopiur_api::common::{ScheduleDefaults, ScratchDefaults};
use kopiur_api::{SnapshotPolicy, Verification};
use kopiur_mover::workspec::{Operation, VerifyTier};

use crate::consts::{
    COMPONENT_LABEL, VERIFY_COMPONENT, VERIFY_INSTANCE_LABEL, VERIFY_MEMBER_LABEL,
    VERIFY_REPO_LABEL,
};
use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::jobs::{CacheVolume, DEEP_SCRATCH_PATH};
use crate::snapshot_schedule::{
    SLOT_REQUEUE_CAP as REQUEUE_CAP, SLOT_REQUEUE_RUNNING as REQUEUE_RUNNING, cron_spec_slot,
};
use crate::snapshot_schedule::{jitter_defaults, tz_defaults};
use kopiur_api::common::CronSpec;
use kopiur_api::snapshot_policy::{DeepVerification, QuickVerification};
mod due_scheduling;
mod fold;
mod golden_direct;
mod jitter;
mod job_naming;
mod label_values;
mod member_fan_out;
mod recorded_names;
mod scratch_volume;
mod single_flight;
mod snapshot_gate;
mod stamp_keys;
mod verify_cap;
mod verify_cap_polls;
mod verify_cap_spawn;
mod work_spec;

/// A verification tier's slot: the shared [`cron_spec_slot`] with no shared zone
/// (verification crons carry their own `timezone`, else the repository default).
fn slot_for(
    seed: &str,
    spec: &CronSpec,
    after: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Result<DateTime<Utc>> {
    cron_spec_slot(seed, spec, None, after, repo_defaults)
}

fn verification(quick: Option<&str>, deep: Option<&str>) -> Verification {
    Verification {
        quick: quick.map(|c| QuickVerification {
            schedule: Some(CronSpec {
                cron: c.into(),
                jitter: None,
                timezone: None,
            }),
            parallel: None,
            file_parallelism: None,
            file_queue_length: None,
            max_errors: None,
        }),
        deep: deep.map(|c| DeepVerification {
            schedule: CronSpec {
                cron: c.into(),
                jitter: None,
                timezone: None,
            },
            storage_class_name: None,
            capacity: None,
            parallel: None,
        }),
        success_expr: None,
        verify_files_percent: None,
    }
}

// --- scheduleDefaults.jitter cascade --------------------------------------
// per-cron `jitter` -> repo `scheduleDefaults.jitter` -> none, for BOTH the
// quick and deep tiers (they share `slot_for`). Asserted by comparing slots:
// the offset is `fnv1a(seed, slot)`-derived, so "the window was applied" is
// proven by matching an explicit own value and differing from the un-jittered
// slot — seed-independent, so it cannot rot.

/// The `after` anchor the jitter tests below share.
fn jitter_after() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-06-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn cron_spec(cron: &str, jitter: Option<&str>) -> CronSpec {
    CronSpec {
        cron: cron.into(),
        jitter: jitter.map(str::to_string),
        timezone: None,
    }
}

// --- #368 fold: entry-keyed per-repo verification state -------------------

fn rref(kind: &str, ns: Option<&str>, name: &str) -> kopiur_api::common::RepositoryRef {
    serde_json::from_value(serde_json::json!({
        "kind": kind,
        "name": name,
        "namespace": ns,
    }))
    .expect("ref")
}

fn keyed(
    refs: &[kopiur_api::common::RepositoryRef],
) -> Vec<(kopiur_api::common::RepositoryRef, String)> {
    refs.iter()
        .map(|r| (r.clone(), kopiur_api::common::repo_key(r, "ns")))
        .collect()
}

fn sample_repo() -> ResolvedRepository {
    use kopiur_api::backend::{Backend, FilesystemBackend};
    use kopiur_api::common::{Encryption, RepositoryMode, SecretKeyRef};
    ResolvedRepository {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: None,
                key: None,
            },
        }),
        kind: kopiur_api::common::RepositoryKind::Repository,
        repo_namespace: Some("ns".into()),
        mover_defaults: None,
        identity_defaults: None,
        schedule_defaults: None,
        on_namespace_delete: Default::default(),
        credential_projection_allowed: false,
        owner_ref: Default::default(),
        mode: RepositoryMode::ReadWrite,
        deletion_protection: None,
        concurrency: None,
        execution: kopiur_api::ExecutionMode::InNamespace,
        mass_deletion_ack: None,
        catalog: None,
        ca_bundle_pem: None,
        unique_id: None,
        refused: None,
    }
}

// --- #456: the (repository x member) verify fan-out -----------------------

/// A policy built the way the apiserver hands one over: a JSON value (what
/// a decoded CR body is) into the typed struct. Never YAML straight
/// into a typed value.
fn selector_policy(sources: serde_json::Value) -> SnapshotPolicy {
    policy_json(serde_json::json!({
        "repository": { "name": "r" },
        "sources": sources,
        "verification": { "quick": { "schedule": { "cron": "*/5 * * * *" } } },
    }))
}

/// See [`selector_policy`].
fn policy_json(spec: serde_json::Value) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "ns" },
        "spec": spec,
    }))
    .expect("typed SnapshotPolicy")
}

fn matched(
    pairs: &[(usize, &[(&str, &str)])],
) -> BTreeMap<usize, Vec<kopiur_api::snapshot::PvcTargetRef>> {
    pairs
        .iter()
        .map(|(index, pvcs)| {
            (
                *index,
                pvcs.iter()
                    .map(|(ns, name)| kopiur_api::snapshot::PvcTargetRef {
                        namespace: (*ns).to_string(),
                        name: (*name).to_string(),
                    })
                    .collect(),
            )
        })
        .collect()
}

/// [`verify_members`] refuses a member-tag collision. Every fixture in
/// this module uses DISTINCT paths, which cannot collide on a 48-bit tag,
/// so the refusal is unreachable here — see
/// [`a_member_tag_collision_is_refused_never_coalesced`] for the arm that
/// exercises it.
fn members_ok(
    policy: &SnapshotPolicy,
    matched: &BTreeMap<usize, Vec<kopiur_api::snapshot::PvcTargetRef>>,
) -> Vec<VerifyMember> {
    verify_members(policy, matched).expect("distinct member paths, so distinct tags")
}

fn paths(members: &[VerifyMember]) -> Vec<String> {
    members
        .iter()
        .map(|m| m.source_path.clone().unwrap_or_default())
        .collect()
}
