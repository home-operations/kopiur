use super::*;

/// #231: every NOT-covered state must say why it is not covered. The old code branded all
/// of them `MaintenanceDisabled` with a message asserting `spec.maintenance.enabled: false`
/// and "no Maintenance references it" — both false when an apply had merely failed, which
/// pointed operators at entirely the wrong knob.
#[test]
fn maintenance_condition_covers_every_coverage_state() {
    use crate::consts::{
        MAINTENANCE_APPLY_FAILED_REASON, MAINTENANCE_CONFIGURED_REASON,
        MAINTENANCE_DISABLED_REASON, MAINTENANCE_NAMESPACE_UNRESOLVED_REASON,
    };

    // Covered, by either party → True, no warning.
    let (status, reason, msg, warn) = maintenance_condition(
        &MaintenanceCoverage::CoveredByManaged,
        "ClusterRepository",
        "expanse",
    );
    assert!(status);
    assert_eq!(reason, MAINTENANCE_CONFIGURED_REASON);
    assert!(!warn);
    assert!(msg.contains("the operator manages a Maintenance"), "{msg}");

    let (status, reason, msg, warn) = maintenance_condition(
        &MaintenanceCoverage::CoveredByForeign,
        "Repository",
        "vault",
    );
    assert!(status);
    assert_eq!(reason, MAINTENANCE_CONFIGURED_REASON);
    assert!(!warn);
    assert!(msg.contains("user-created Maintenance"), "{msg}");

    // A deliberate opt-out keeps its message — which is now provably true, since
    // `maintenance_action` only reaches this state with `enabled == false`.
    let (status, reason, msg, warn) =
        maintenance_condition(&MaintenanceCoverage::DisabledBySpec, "Repository", "vault");
    assert!(!status);
    assert_eq!(reason, MAINTENANCE_DISABLED_REASON);
    assert!(!warn, "a deliberate opt-out must not warn");
    assert!(msg.contains("spec.maintenance.enabled: false"), "{msg}");

    // THE #231 STATE: enabled, nothing covers the repo, and the apply failed. It must NOT
    // read as "disabled", and it must name the namespace so the operator can act.
    let (status, reason, msg, warn) = maintenance_condition(
        &MaintenanceCoverage::ApplyFailed {
            namespace: "kopiur-system".into(),
        },
        "ClusterRepository",
        "expanse",
    );
    assert!(!status);
    assert_eq!(reason, MAINTENANCE_APPLY_FAILED_REASON);
    assert!(warn, "a failed apply is a real problem: warn");
    assert!(msg.contains("maintenance is enabled"), "{msg}");
    assert!(msg.contains("kopiur-system"), "{msg}");
    assert!(msg.contains("RBAC"), "{msg}");
    assert!(
        !msg.contains("spec.maintenance.enabled: false"),
        "must never claim the user disabled maintenance: {msg}"
    );
    // The message is a pure function of (coverage, kind, name) — no interpolated apply
    // error. `ensure_maintenance` now runs on EVERY reconcile and suppresses an unchanged
    // condition by BYTE COMPARISON, so an error string that varies between attempts (a
    // Conflict naming a resourceVersion) would defeat that guard and spin status writes +
    // Events at full speed. The verbatim error belongs in the log, not the condition.
    let (_, _, again, _) = maintenance_condition(
        &MaintenanceCoverage::ApplyFailed {
            namespace: "kopiur-system".into(),
        },
        "ClusterRepository",
        "expanse",
    );
    assert_eq!(msg, again, "the condition message must be byte-stable");

    // Unplaceable cluster-repo Maintenance keeps its own distinct reason.
    let (status, reason, _, warn) = maintenance_condition(
        &MaintenanceCoverage::Unresolved,
        "ClusterRepository",
        "expanse",
    );
    assert!(!status);
    assert_eq!(reason, MAINTENANCE_NAMESPACE_UNRESOLVED_REASON);
    assert!(warn);
}

fn maint_referencing(
    name: &str,
    ns: &str,
    r: RepositoryRef,
    owner: Option<OwnerReference>,
) -> Maintenance {
    let mut m = Maintenance::new(
        name,
        MaintenanceSpec {
            repository: r,
            schedule: default_maintenance_schedule(),
            ownership: Ownership {
                owner: "lease".into(),
                owner_aliases: Vec::new(),
                takeover_policy: Default::default(),
            },
            mover: None,
            failure_policy: None,
            credential_projection: None,
            readiness: None,
        },
    );
    m.metadata.namespace = Some(ns.into());
    m.metadata.owner_references = owner.map(|o| vec![o]);
    m
}

#[test]
fn repo_status_to_inputs_maps_fields_and_sentinels() {
    use kopiur_api::preflight::UNKNOWN_AGE;
    use kopiur_api::repository::{RepositoryHealthStatus, RepositoryPhase, StorageStats};
    let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T01:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let storage = StorageStats {
        snapshot_count: Some(7),
        total_size: None,
        total_size_bytes: Some(4096),
        last_observed_at: None,
        index_blob_count: Some(3),
        index_blob_count_at: None,
    };
    let health = RepositoryHealthStatus {
        last_healthy_at: Some("2026-01-01T00:00:00Z".into()),
        ..Default::default()
    };
    let conds = vec![Condition {
        type_: "BackendReachable".into(),
        status: "False".into(),
        reason: "RepositoryVanished".into(),
        message: "x".into(),
        last_transition_time: Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ),
        observed_generation: None,
    }];
    let inputs = repo_status_to_inputs(
        Some(&RepositoryPhase::Ready),
        &conds,
        Some(&storage),
        Some(&health),
        Some("2026-01-01T00:30:00Z"),
        now,
    );
    assert_eq!(inputs.repository_phase, "Ready");
    assert!(inputs.repository_ready);
    assert!(!inputs.backend_reachable, "BackendReachable=False ⇒ false");
    assert_eq!(inputs.snapshot_count, 7);
    assert!(inputs.snapshot_count_known);
    assert_eq!(inputs.index_blob_count, 3);
    assert!(inputs.index_blob_count_known);
    assert_eq!(inputs.size_bytes, 4096);
    assert!(inputs.size_bytes_known);
    assert!(inputs.last_healthy_known);
    assert_eq!(inputs.last_healthy_age_seconds, 3600);
    assert!(inputs.last_reverify_known);
    assert_eq!(inputs.last_reverify_age_seconds, 1800);

    // Absent status ⇒ fail-closed sentinels; absent BackendReachable ⇒ reachable.
    let empty = repo_status_to_inputs(None, &[], None, None, None, now);
    assert!(!empty.repository_ready);
    assert!(
        empty.backend_reachable,
        "no condition ⇒ no evidence of failure"
    );
    assert_eq!(empty.snapshot_count, UNKNOWN_AGE);
    assert!(!empty.snapshot_count_known, "unobserved count ⇒ not known");
    assert_eq!(empty.size_bytes, UNKNOWN_AGE);
    assert!(!empty.size_bytes_known);
    assert!(!empty.index_blob_count_known);
    assert!(!empty.last_healthy_known);
    assert_eq!(empty.last_healthy_age_seconds, UNKNOWN_AGE);
}

#[test]
fn maintenance_recency_takes_max_across_modes_and_matches() {
    use kopiur_api::maintenance::{MaintenanceStatus, RunStatus};
    use kopiur_api::preflight::UNKNOWN_AGE;
    let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T02:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);

    let mut m = maint_referencing(
        "nas",
        "apps",
        ref_of(RepositoryKind::Repository, "nas", None),
        Some(dummy_owner("Repository", "nas")),
    );
    m.status = Some(MaintenanceStatus {
        // full handled at 00:00; quick *ran* at 01:30 (the most recent — e.g. a
        // manual run-now, mover-written `lastRunAt`). Max ⇒ 30 min ago.
        full: Some(RunStatus {
            last_handled_at: Some("2026-01-01T00:00:00Z".into()),
            ..Default::default()
        }),
        quick: Some(RunStatus {
            last_run_at: Some("2026-01-01T01:30:00Z".into()),
            ..Default::default()
        }),
        ..Default::default()
    });
    // Unrelated repo — must be ignored.
    let other = maint_referencing(
        "other",
        "apps",
        ref_of(RepositoryKind::Repository, "different", None),
        None,
    );

    let (has_run, age) = maintenance_recency(
        vec![m.clone(), other],
        RepositoryKind::Repository,
        "nas",
        Some("apps"),
        now,
    );
    assert!(has_run);
    assert_eq!(
        age, 1800,
        "max of full/quick lastRun/lastHandled = 01:30 ⇒ 30m"
    );

    // No matching Maintenance ⇒ fail-closed.
    let (has_run, age) = maintenance_recency(
        Vec::<Maintenance>::new(),
        RepositoryKind::Repository,
        "nas",
        Some("apps"),
        now,
    );
    assert!(!has_run);
    assert_eq!(age, UNKNOWN_AGE);
}

#[test]
fn classify_maintenance_distinguishes_managed_foreign_and_unrelated() {
    let managed = maint_referencing(
        "nas",
        "apps",
        ref_of(RepositoryKind::Repository, "nas", None),
        Some(dummy_owner("Repository", "nas")),
    );
    let foreign = maint_referencing(
        "user-maint",
        "apps",
        ref_of(RepositoryKind::Repository, "nas", None),
        None,
    );
    let unrelated = maint_referencing(
        "other",
        "apps",
        ref_of(RepositoryKind::Repository, "different", None),
        None,
    );

    // Managed only.
    let (f, m) = classify_maintenance(
        vec![managed.clone(), unrelated.clone()],
        RepositoryKind::Repository,
        "Repository",
        "nas",
        Some("apps"),
    );
    assert!(!f);
    assert_eq!(
        m.as_ref().and_then(|m| m.metadata.name.as_deref()),
        Some("nas")
    );

    // Foreign only.
    let (f, m) = classify_maintenance(
        vec![foreign.clone()],
        RepositoryKind::Repository,
        "Repository",
        "nas",
        Some("apps"),
    );
    assert!(f);
    assert!(m.is_none());

    // Both present: foreign flagged AND managed found (so a stale managed one
    // is removed while deferring to the user's).
    let (f, m) = classify_maintenance(
        vec![managed, foreign],
        RepositoryKind::Repository,
        "Repository",
        "nas",
        Some("apps"),
    );
    assert!(f);
    assert!(m.is_some());
}

#[test]
fn classify_maintenance_matches_cluster_repository_by_owner_ref() {
    let managed = maint_referencing(
        "hetzner",
        "kopia-system",
        ref_of(RepositoryKind::ClusterRepository, "hetzner", None),
        Some(dummy_owner("ClusterRepository", "hetzner")),
    );
    let (f, m) = classify_maintenance(
        vec![managed],
        RepositoryKind::ClusterRepository,
        "ClusterRepository",
        "hetzner",
        None,
    );
    assert!(!f);
    assert!(m.is_some());
}
