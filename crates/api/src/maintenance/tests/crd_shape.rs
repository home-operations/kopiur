use super::*;

#[test]
fn maintenance_crd_metadata_is_correct() {
    let crd = Maintenance::crd();
    assert_eq!(crd.spec.group, "kopiur.home-operations.com");
    assert_eq!(crd.spec.names.kind, "Maintenance");
    assert_eq!(crd.spec.scope, "Namespaced");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
}

#[test]
fn maintenance_roundtrip_matches_adr_shape() {
    // Mirrors ADR-0001 §3.7.
    let yaml = r#"
repository:
  kind: Repository
  name: nas-primary
schedule:
  quick: { cron: "0 */6 * * *", jitter: 30m }
  full:  { cron: "0 3 * * 0", jitter: 1h }
  timezone: UTC
ownership:
  owner: "kopia-operator/nas-primary"
  takeoverPolicy: PromptCondition
mover:
  resources: { requests: { cpu: 250m, memory: 1Gi }, limits: { cpu: "2", memory: 4Gi } }
  securityContext: { runAsUser: 1000, runAsNonRoot: true }
  podSecurityContext: { fsGroup: 1000 }
failurePolicy:
  backoffLimit: 1
  activeDeadlineSeconds: 14400
"#;
    let spec: MaintenanceSpec = from_yaml(yaml);
    assert_eq!(spec.repository.kind, RepositoryKind::Repository);
    // The mover security contexts (container + pod) round-trip on Maintenance too.
    let mover = spec.mover.as_ref().expect("mover");
    assert_eq!(
        mover.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000)
    );
    assert_eq!(
        mover.pod_security_context.as_ref().and_then(|p| p.fs_group),
        Some(1000)
    );
    assert_eq!(spec.schedule.quick.cron, "0 */6 * * *");
    assert_eq!(spec.schedule.quick.jitter.as_deref(), Some("30m"));
    assert_eq!(spec.schedule.full.cron, "0 3 * * 0");
    assert_eq!(spec.schedule.timezone.as_deref(), Some("UTC"));
    assert_eq!(spec.ownership.owner, "kopia-operator/nas-primary");
    assert_eq!(
        spec.ownership.takeover_policy,
        TakeoverPolicy::PromptCondition
    );
    assert_eq!(
        spec.failure_policy
            .as_ref()
            .unwrap()
            .active_deadline_seconds,
        Some(14400)
    );

    let json = serde_json::to_value(&spec).expect("serialize");
    let reparsed: MaintenanceSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn maintenance_status_roundtrips() {
    // Mirrors ADR-0001 §3.7 status block.
    let yaml = r#"
ownership:
  owner: "kopia-operator/nas-primary"
  claimedAt: 2026-05-12T08:14:02Z
quick:
  lastRunAt: 2026-05-24T12:00:11Z
  nextScheduledAt: 2026-05-24T18:00:00Z
  consecutiveFailures: 0
  lastContentReclaimedBytes: 1234567
full:
  lastRunAt: 2026-05-19T03:01:42Z
  nextScheduledAt: 2026-05-26T03:00:00Z
  consecutiveFailures: 0
  lastContentReclaimedBytes: 89456789012
"#;
    let status: MaintenanceStatus = from_yaml(yaml);
    assert_eq!(
        status.ownership.as_ref().unwrap().owner.as_deref(),
        Some("kopia-operator/nas-primary")
    );
    assert_eq!(
        status.quick.as_ref().unwrap().last_content_reclaimed_bytes,
        Some(1234567)
    );
    assert_eq!(
        status.full.as_ref().unwrap().last_content_reclaimed_bytes,
        Some(89456789012)
    );

    let json = serde_json::to_value(&status).unwrap();
    let reparsed: MaintenanceStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);
}

/// #458: the post-maintenance index-blob recount, parsed the cluster's way.
#[test]
fn observed_index_blobs_roundtrips_camel_case() {
    let status: MaintenanceStatus =
        from_yaml("observedIndexBlobs:\n  count: 312\n  observedAt: 2026-06-02T09:30:00Z\n");
    let obs = status.observed_index_blobs.as_ref().expect("decodes");
    assert_eq!(obs.count, 312);
    assert_eq!(obs.observed_at, "2026-06-02T09:30:00Z");
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["observedIndexBlobs"]["count"], 312);
    assert_eq!(
        json["observedIndexBlobs"]["observedAt"],
        "2026-06-02T09:30:00Z"
    );
    let reparsed: MaintenanceStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);

    // Absent stays elided: a run that could not recount must not publish a
    // zero count, which would read as a perfectly healthy index.
    let empty: MaintenanceStatus = from_yaml("{}\n");
    assert!(empty.observed_index_blobs.is_none());
    assert!(
        serde_json::to_value(&empty)
            .unwrap()
            .get("observedIndexBlobs")
            .is_none()
    );
}

/// The CRD must actually carry the recount sub-object, with both keys — the
/// repository reconciler reads them by name.
#[test]
fn maintenance_crd_exposes_observed_index_blobs() {
    let crd = serde_json::to_value(Maintenance::crd()).expect("crd");
    let props = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["status"]["properties"]
        ["observedIndexBlobs"]["properties"];
    assert_eq!(props["count"]["type"], "integer");
    assert_eq!(props["observedAt"]["type"], "string");
}

#[test]
fn repository_maintenance_defaults_to_enabled() {
    // An empty `spec.maintenance: {}` is default-on with no overrides.
    let m: RepositoryMaintenanceSpec = from_yaml("{}\n");
    assert!(
        m.enabled,
        "absent `enabled` must default to true (default-on)"
    );
    assert!(m.schedule.is_none());
    assert!(m.namespace.is_none());
    assert!(m.takeover_policy.is_none());
    // The constructed Default agrees with the deserialized `{}`.
    assert_eq!(m, RepositoryMaintenanceSpec::default());
}

#[test]
fn repository_maintenance_roundtrip_with_overrides() {
    let yaml = r#"
enabled: false
schedule:
  quick: { cron: "0 */4 * * *", jitter: 20m }
  full:  { cron: "30 2 * * *", jitter: 45m }
  timezone: America/Chicago
takeoverPolicy: Force
namespace: kopia-system
failurePolicy:
  backoffLimit: 2
"#;
    let m: RepositoryMaintenanceSpec = from_yaml(yaml);
    assert!(!m.enabled);
    let s = m.schedule.as_ref().expect("schedule");
    assert_eq!(s.quick.cron, "0 */4 * * *");
    assert_eq!(s.full.jitter.as_deref(), Some("45m"));
    assert_eq!(s.timezone.as_deref(), Some("America/Chicago"));
    assert_eq!(m.takeover_policy, Some(TakeoverPolicy::Force));
    assert_eq!(m.namespace.as_deref(), Some("kopia-system"));
    assert_eq!(m.failure_policy.as_ref().unwrap().backoff_limit, Some(2));

    let json = serde_json::to_value(&m).expect("serialize");
    let reparsed: RepositoryMaintenanceSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(m, reparsed);
}

#[test]
fn default_maintenance_schedule_is_quick_6h_full_daily() {
    let s = default_maintenance_schedule();
    assert_eq!(s.quick.cron, "0 */6 * * *");
    assert_eq!(s.quick.jitter.as_deref(), Some("30m"));
    assert_eq!(s.full.cron, "0 3 * * *");
    assert_eq!(s.full.jitter.as_deref(), Some("1h"));
    assert!(s.timezone.is_none());
}

#[test]
fn run_status_last_outcome_round_trips() {
    use crate::common::RunVerdict;
    let rs: RunStatus = from_yaml("lastRunAt: \"2026-12-11T03:00:00Z\"\nlastOutcome: Failed\n");
    assert_eq!(rs.last_outcome, Some(RunVerdict::Failed));
    assert_eq!(
        serde_json::to_value(&rs).unwrap(),
        serde_json::json!({ "lastRunAt": "2026-12-11T03:00:00Z", "lastOutcome": "Failed" })
    );
    // Absent stays absent on the wire (legacy statuses round-trip unchanged).
    assert_eq!(
        serde_json::to_value(RunStatus::default()).unwrap(),
        serde_json::json!({})
    );
}
