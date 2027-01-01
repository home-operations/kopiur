use super::*;

// The imports the reconciler's root module used to carry for these tests
// (they reached them through `use super::*`) before it was split.
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::runtime::controller::Action;
use kube::runtime::events::EventType;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::backend::Backend;
use kopiur_api::common::{FailureBlock, NamespaceDeletePolicy, RepositoryKind, RepositoryRef};
use kopiur_api::snapshot::SnapshotPhase;
use kopiur_api::{DeletionPolicy, Origin, Snapshot, SnapshotPolicy};

use kopiur_mover::workspec::{MoverWorkSpec, Operation};

use crate::consts::{
    INHERIT_APPLIED_REASON, INHERIT_FALLBACK_REASON, INHERIT_OVERRIDDEN_REASON,
    INHERIT_PINNED_NO_UID_REASON, SKIP_SNAPSHOT_CLEANUP_ANNOTATION, SOURCE_STAGED_CONDITION,
    SOURCE_STAGED_REASON,
};
use crate::context::Context;
use crate::error::Error;
use crate::io;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

use kopiur_api::common::ScheduleDeletePolicy;
use kopiur_api::consts::PRUNED_BY_ANNOTATION;
use kopiur_api::snapshot::PrunedBy;
mod build_backup_run_knobs;
mod build_backup_run_sources;
mod cache_claims;
mod counts_toward_breaker;
mod deletion_blockers_and_backfill;
mod deletion_messages;
mod deletion_world;
mod effective_deletion_policy;
mod golden_deletes;
mod golden_direct;
mod golden_pin;
mod identity_and_origin;
mod inherit_heal;
#[cfg(test)]
mod inherit_verdict_tests;
mod job_placement;
mod label_values;
mod launch_holds;
mod missing_source_pvc;
mod mover_job_rendering;
mod owner_and_breaker_state;
mod per_run_mover;
mod pin_job_names;
mod plan_deletion_intents;
mod plan_deletion_table;
mod plan_prune;
mod pool_gate;
mod post_hook_gate;
mod production_sources;
mod recipe_placement;
mod recorded_meta_tests;
mod recorded_names;
mod repository_shaped_failure_gate;
mod run_decisions;
mod server_breaker;
mod server_deletes;
mod server_runs;
mod snapdel_cache_and_throttle;
mod snapdel_serialized_admission;
mod staged_teardown_and_pin_jobs;
mod tags_for_tests;

mod capture_tests;

fn ann(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn sample_policy() -> kopiur_api::SnapshotPolicy {
    kopiur_api::SnapshotPolicy::new(
        "pg",
        kopiur_api::SnapshotPolicySpec {
            repository: Some(kopiur_api::common::RepositoryRef {
                kind: Default::default(),
                name: "r".into(),
                namespace: None,
            }),
            repositories: vec![],
            identity: None,
            sources: vec![],
            copy_method: Default::default(),
            volume_snapshot_class_name: None,
            staging: None,
            group_by: None,
            retention: None,
            default_deletion_policy: None,
            compression: None,
            files: None,
            extra_args: vec![],
            kopia_args: None,
            error_handling: None,
            upload: None,
            verification: None,
            preflight: None,
            suspend: false,
            hooks: None,
            mover: None,
            credential_projection: None,
            deletion: None,
            adoption: None,
            readiness: None,
            trigger: None,
        },
    )
}

// backend_to_repository_connect's exhaustive every-variant test moved with
// the fn to `kopiur_mover::repo_meta`.

// --- build_backup_run: the source volume (PVC vs inline NFS) glue ----------

fn resolved_s3_repo() -> io::ResolvedRepository {
    use kopiur_api::backend::S3Backend;
    use kopiur_api::common::{Encryption, SecretKeyRef};
    io::ResolvedRepository {
        // An object-store repo so there is no repo volume to mount — isolates
        // the SOURCE-volume assertion.
        backend: Backend::S3(S3Backend {
            bucket: "b".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth: None,
            tls: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "creds".into(),
                namespace: None,
                key: Some("KOPIA_PASSWORD".into()),
            },
        }),
        kind: kopiur_api::common::RepositoryKind::Repository,
        repo_namespace: Some("media-ns".into()),
        mover_defaults: None,
        identity_defaults: None,
        schedule_defaults: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        credential_projection_allowed: false,
        owner_ref: Default::default(),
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

fn config_with_source(name: &str, source: kopiur_api::snapshot_policy::Source) -> SnapshotPolicy {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    use kopiur_api::snapshot_policy::SnapshotPolicySpec;
    SnapshotPolicy::new(
        name,
        SnapshotPolicySpec {
            repository: Some(RepositoryRef {
                kind: RepositoryKind::Repository,
                name: "repo".into(),
                namespace: None,
            }),
            repositories: vec![],
            identity: None,
            sources: vec![source],
            copy_method: Default::default(),
            volume_snapshot_class_name: None,
            staging: None,
            group_by: None,
            retention: None,
            default_deletion_policy: None,
            compression: None,
            files: None,
            extra_args: vec![],
            kopia_args: None,
            error_handling: None,
            upload: None,
            verification: None,
            preflight: None,
            suspend: false,
            hooks: None,
            mover: None,
            credential_projection: None,
            deletion: None,
            adoption: None,
            readiness: None,
            trigger: None,
        },
    )
}

fn dummy_backup() -> Snapshot {
    Snapshot::new(
        "b1",
        kopiur_api::snapshot::SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: None,
            tags: None,
            failure_policy: None,
            deletion_policy: None,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    )
}

/// Base facts: external (live owner), live namespace, breaker allowed, policy
/// Delete. Each test overrides only the fields it's exercising — keeps every
/// call site legible, matching `DeletionFacts`'s own rationale.
fn base_facts(annotations: &BTreeMap<String, String>) -> DeletionFacts<'_> {
    DeletionFacts {
        policy: DeletionPolicy::Delete,
        annotations,
        owner: OwnerState::Alive,
        cascade: ScheduleDeletePolicy::Retain,
        ns_terminating: false,
        ns_policy: None,
        breaker: BreakerState::Allowed,
    }
}

/// Annotations carrying a `pruned-by: <kind>` stamp.
fn pruned(kind: PrunedBy) -> BTreeMap<String, String> {
    ann(&[(PRUNED_BY_ANNOTATION, kind.annotation_value())])
}

// -- schedule_owner_ref / owner_state_from --------------------------------

fn schedule_owner_ref_fixture(uid: &str) -> OwnerReference {
    OwnerReference {
        api_version: crate::consts::API_VERSION.to_string(),
        kind: "SnapshotSchedule".to_string(),
        name: "nightly".to_string(),
        uid: uid.to_string(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    }
}

fn schedule_fixture(uid: &str, terminating: bool) -> kopiur_api::SnapshotSchedule {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;

    let mut sched = kopiur_api::SnapshotSchedule::new(
        "nightly",
        kopiur_api::SnapshotScheduleSpec {
            policy_ref: Some(kopiur_api::common::PolicyRef {
                name: "pg".into(),
                namespace: None,
            }),
            policy_selector: None,
            schedule: kopiur_api::ScheduleSpec {
                cron: "H 2 * * *".into(),
                jitter: None,
                timezone: None,
                run_on_create: false,
                suspend: false,
                concurrency_policy: kopiur_api::ConcurrencyPolicy::Forbid,
                starting_deadline_seconds: None,
            },
            failed_jobs_history_limit: None,
            deletion: None,
            readiness: None,
        },
    );
    sched.metadata.namespace = Some("media".into());
    sched.metadata.uid = Some(uid.to_string());
    if terminating {
        sched.metadata.deletion_timestamp = Some(Time(k8s_openapi::jiff::Timestamp::now()));
    }
    sched
}

// -- breaker_state / clamp_ack --------------------------------------------

fn t(secs: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(secs, 0).unwrap()
}

// -- mass_deletion_ack_command / hold message ------------------------------

fn rref(kind: kopiur_api::common::RepositoryKind, name: &str, ns: Option<&str>) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: name.into(),
        namespace: ns.map(Into::into),
    }
}

// --- moverDefaults podLabels/podAnnotations reach a backup mover pod (M6) ---
//
// The reconciler's own Job-build path is async + kube IO, so this pins the pure
// DATA PATH it is made of, end to end and in the same order: the repository's
// `moverDefaults` → `resolve_mover` → the `MoverJobInputs` fields the backup
// site sets → `build_job`. A field dropped at any link fails here.

/// Render a mover Job the way a reconciler does — the real label set from that
/// site's own label builder, through the real `build_job`.
fn render_mover_job(
    labels: BTreeMap<String, String>,
    resolved_mover: &kopiur_api::common::ResolvedMover,
) -> k8s_openapi::api::batch::v1::Job {
    render_mover_job_for_snapshot(labels, resolved_mover, "db-1", "job-1")
}

fn render_mover_job_for_snapshot(
    labels: BTreeMap<String, String>,
    resolved_mover: &kopiur_api::common::ResolvedMover,
    snapshot: &str,
    job_name: &str,
) -> k8s_openapi::api::batch::v1::Job {
    use kopiur_mover::jobs::{JobLimits, MoverJobInputs, build_job};
    let mut ws = sample_backup_work_spec();
    ws.target_ref.name = snapshot.to_string();
    build_job(&MoverJobInputs {
        name: job_name,
        namespace: "prod",
        owner: kopiur_mover::jobs::owner_ref("Snapshot", snapshot, "uid-1"),
        work_spec: &ws,
        image: "ghcr.io/kopiur/mover:test",
        image_pull_policy: None,
        image_pull_secrets: &[],
        limits: JobLimits::default(),
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels,
        source_volume: None,
        repo_volume: None,
        creds_secrets: Vec::new(),
        result_configmap: None,
        service_account: None,
        passthrough_env: Vec::new(),
        extra_env: Vec::new(),
        annotations: BTreeMap::new(),
        cache_volume: Default::default(),
        scratch_volume: None,
        readiness_exec: None,
    })
    .expect("the Job builds")
}

fn rendered_labels(job: &k8s_openapi::api::batch::v1::Job) -> BTreeMap<String, String> {
    job.metadata.labels.clone().unwrap_or_default()
}

fn rendered_pod_labels(job: &k8s_openapi::api::batch::v1::Job) -> BTreeMap<String, String> {
    job.spec
        .as_ref()
        .expect("spec")
        .template
        .metadata
        .as_ref()
        .expect("pod template metadata")
        .labels
        .clone()
        .unwrap_or_default()
}

/// A minimal backup work spec for the Job-build assertion above.
fn sample_backup_work_spec() -> kopiur_mover::workspec::MoverWorkSpec {
    use kopiur_mover::workspec::{
        DirectConnect, MoverOptions, MoverWorkSpec, Operation, ResolvedIdentity, SnapshotOp,
        TargetRef,
    };
    MoverWorkSpec {
        version: 1,
        operation: Operation::Snapshot(SnapshotOp {
            stdin: None,
            source_path: "/data".into(),
            tags: BTreeMap::new(),
            policy: Default::default(),
            fail_fast: None,
            upload_limit_mb: None,
            force_hash_percent: None,
            create_extra_args: vec![],
            description: None,
        }),
        identity: ResolvedIdentity {
            username: "db".into(),
            hostname: "prod".into(),
            source_path: "/data".into(),
        },
        repository: DirectConnect::Filesystem {
            path: "/repo".into(),
        }
        .into(),
        target_ref: TargetRef {
            api_version: crate::consts::API_VERSION.into(),
            kind: "Snapshot".into(),
            name: "db-1".into(),
            namespace: "prod".into(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    }
}

// --- Snapshot.spec.mover: per-run override over the policy's (#464) --------

/// A `Snapshot` carrying a per-run `mover`, decoded the cluster's way.
fn backup_with_mover(mover_json: serde_json::Value) -> Snapshot {
    let mut backup = dummy_backup();
    backup.spec.mover = Some(serde_json::from_value(mover_json).expect("valid MoverSpec JSON"));
    backup
}

/// A `SnapshotPolicy` with one PVC source and the given `mover` JSON.
fn policy_with_mover(mover_json: serde_json::Value) -> SnapshotPolicy {
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let mut cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "data".into(),
            }),
            ..Default::default()
        },
    );
    cfg.spec.mover = Some(serde_json::from_value(mover_json).expect("valid MoverSpec JSON"));
    cfg
}
