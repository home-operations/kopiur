//! Job-level metadata and limits: the result ConfigMap, the work-spec size
//! guard, backoff, deadline, TTL and annotations.

use super::*;

#[test]
fn result_config_map_is_result_only_and_cr_owned() {
    let ws = sample_work_spec();
    let cm = build_result_config_map(&inputs(&ws, JobLimits::default()));
    assert_eq!(cm.metadata.name.as_deref(), Some("db-1"));
    assert_eq!(cm.metadata.namespace.as_deref(), Some("prod"));
    // No work-spec payload: the spec rides the Job env, and the absent
    // `work-spec.json` key keeps the orphan sweep from ever matching it.
    assert!(cm.data.is_none());
    // Owner reference present so GC reaps it with the CR.
    assert_eq!(
        cm.metadata.owner_references.as_ref().unwrap()[0].uid,
        "uid-123"
    );
}

#[test]
fn build_job_refuses_an_oversized_work_spec() {
    let mut ws = sample_work_spec();
    // Inflate past MAX_WORK_SPEC_BYTES via a pathological ignore list.
    if let Operation::Snapshot(op) = &mut ws.operation {
        op.policy.ignore = vec!["x".repeat(1024); MAX_WORK_SPEC_BYTES / 1024 + 8];
    }
    let err = build_job(&inputs(&ws, JobLimits::default())).unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, BuildJobError::TooLarge { .. }), "{msg}");
    assert!(msg.contains("CA bundle"), "{msg}");
    assert!(msg.contains("byte limit for a pod env var"), "{msg}");
}

#[test]
fn job_applies_backoff_and_deadline_from_limits() {
    let ws = sample_work_spec();
    let limits = JobLimits {
        backoff_limit: 5,
        active_deadline_seconds: Some(7200),
        ttl_seconds_after_finished: Some(3600),
    };
    let job = build_job(&inputs(&ws, limits)).unwrap();
    let spec = job.spec.as_ref().unwrap();
    assert_eq!(spec.backoff_limit, Some(5));
    assert_eq!(spec.active_deadline_seconds, Some(7200));
    // TTL flows through so recurring (per-slot) Jobs self-clean.
    assert_eq!(spec.ttl_seconds_after_finished, Some(3600));
    let pod = spec.template.spec.as_ref().unwrap();
    assert_eq!(pod.restart_policy.as_deref(), Some("Never"));
    assert_eq!(pod.containers[0].name, "mover");
}

#[test]
fn ttl_is_none_by_default_so_backup_restore_jobs_persist_for_gc() {
    assert_eq!(JobLimits::default().ttl_seconds_after_finished, None);
    // A default-limits Job must not set ttlSecondsAfterFinished (owner-ref GC
    // reaps one-Job-per-CR runs; no regression for backup/restore).
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    assert_eq!(
        job.spec.unwrap().ttl_seconds_after_finished,
        None,
        "default Jobs must not auto-expire"
    );
}

#[test]
fn annotations_flow_onto_job_metadata() {
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.annotations = std::collections::BTreeMap::from([(
        "kopiur.home-operations.com/maintenance-slot".to_string(),
        "2026-06-06T03:00:00+00:00".to_string(),
    )]);
    let job = build_job(&i).unwrap();
    assert_eq!(
        job.metadata.annotations.unwrap()["kopiur.home-operations.com/maintenance-slot"],
        "2026-06-06T03:00:00+00:00"
    );
    // Empty annotations must leave the field unset (no churn for other runs).
    let bare = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    assert!(bare.metadata.annotations.is_none());
}

#[test]
fn default_backoff_limit_is_two() {
    assert_eq!(JobLimits::default().backoff_limit, 2);
    // The struct default carries no explicit deadline; build_job supplies the
    // built-in backstop (see deadline_defaults_to_48h_backstop_when_unset).
    assert_eq!(JobLimits::default().active_deadline_seconds, None);
}

#[test]
fn deadline_defaults_to_48h_backstop_when_unset() {
    // #103: a mover Job with no explicit failurePolicy.activeDeadlineSeconds
    // must still carry the built-in wall-clock cap so it can never linger
    // Active forever.
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    assert_eq!(
        job.spec.unwrap().active_deadline_seconds,
        Some(DEFAULT_JOB_ACTIVE_DEADLINE_SECONDS),
    );
    assert_eq!(DEFAULT_JOB_ACTIVE_DEADLINE_SECONDS, 172_800);
}
