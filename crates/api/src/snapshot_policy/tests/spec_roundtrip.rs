use super::*;

#[test]
fn backup_config_roundtrip_matches_adr_shape() {
    // Mirrors ADR-0001 §3.3.
    let yaml = r#"
repository:
  kind: Repository
  name: nas-primary
  namespace: backups
identity:
  username: "postgres-data"
  hostname: "billing"
sources:
  - pvc: { name: postgres-data }
    sourcePathOverride: /data
copyMethod: Snapshot
volumeSnapshotClassName: csi-snap-class
groupBy: VolumeGroupSnapshot
retention:
  keepLatest: 10
  keepDaily: 14
defaultDeletionPolicy: Delete
compression:
  compressor: zstd
  neverCompress: ["*.zip", "*.gz", "*.mp4"]
files:
  ignoreRules: ["*.tmp", "*/cache/*", "lost+found"]
  ignoreCacheDirs: true
  ignoreIdenticalSnapshots: true
extraArgs: []
hooks:
  beforeSnapshot:
    - workloadExec:
        podSelector: { matchLabels: { app: postgres } }
        container: postgres
        command: ["pg_start_backup", "snap"]
        timeout: 2m
  afterSnapshot:
    - workloadExec:
        podSelector: { matchLabels: { app: postgres } }
        container: postgres
        command: ["pg_stop_backup"]
        timeout: 2m
mover:
  resources:
    requests: { cpu: 250m, memory: 512Mi }
    limits: { cpu: "2", memory: 4Gi }
  cache:
    capacity: 16Gi
    storageClassName: fast-ssd
  securityContext:
    runAsUser: 1000
    runAsGroup: 1000
    runAsNonRoot: true
    allowPrivilegeEscalation: false
    capabilities: { drop: ["ALL"] }
    seccompProfile: { type: RuntimeDefault }
  podSecurityContext:
    fsGroup: 1000
    fsGroupChangePolicy: OnRootMismatch
"#;
    let spec: SnapshotPolicySpec = from_yaml(yaml);
    let repo = spec.repository.as_ref().expect("repository");
    assert_eq!(repo.kind, RepositoryKind::Repository);
    assert_eq!(repo.name, "nas-primary");
    assert_eq!(spec.sources.len(), 1);
    assert_eq!(spec.sources[0].pvc.as_ref().unwrap().name, "postgres-data");
    assert_eq!(
        spec.sources[0].source_path_override.as_deref(),
        Some("/data")
    );
    assert_eq!(spec.copy_method, CopyMethod::Snapshot);
    assert_eq!(spec.group_by, Some(GroupBy::VolumeGroupSnapshot));
    assert_eq!(spec.default_deletion_policy, Some(DeletionPolicy::Delete));
    let comp = spec.compression.as_ref().unwrap();
    assert_eq!(comp.compressor.as_deref(), Some("zstd"));
    let files = spec.files.as_ref().unwrap();
    assert_eq!(files.ignore_rules.len(), 3);
    assert!(files.ignore_cache_dirs);
    assert!(spec.extra_args.is_empty());
    let hooks = spec.hooks.as_ref().unwrap();
    assert_eq!(hooks.before_snapshot.len(), 1);
    assert_eq!(hooks.before_snapshot[0].kind_str(), "WorkloadExec");
    // Both the container- and pod-level security contexts round-trip on the mover.
    let mover = spec.mover.as_ref().expect("mover");
    assert_eq!(
        mover.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000)
    );
    assert_eq!(
        mover.pod_security_context.as_ref().and_then(|p| p.fs_group),
        Some(1000)
    );
    // Container UID/GID match + fsGroup is unprivileged (no namespace opt-in).
    assert!(!mover.requires_privilege());

    let json = serde_json::to_value(&spec).expect("serialize");
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn credential_projection_roundtrip() {
    // Opt-in projection now lives on the recipe (SnapshotPolicy), parses the
    // cluster's way, and round-trips.
    let yaml = r#"
repository: { kind: ClusterRepository, name: shared }
sources:
  - pvc: { name: data }
retention: { keepLatest: 5 }
credentialProjection:
  enabled: true
"#;
    let spec: SnapshotPolicySpec = from_yaml(yaml);
    assert_eq!(
        spec.credential_projection.as_ref().map(|p| p.enabled),
        Some(true)
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["credentialProjection"]["enabled"], true);
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent ⇒ None (self-managed default); not serialized.
    let bare: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    assert!(bare.credential_projection.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("credentialProjection")
            .is_none()
    );
    // Empty `{}` defaults enabled=false (opt-in).
    let empty: SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\ncredentialProjection: {}\n",
    );
    assert_eq!(empty.credential_projection.map(|p| p.enabled), Some(false));
}

#[test]
fn backup_config_minimal_selector_source() {
    // Mirrors ADR-0001 §5.4 (multi-PVC selector).
    let yaml = r#"
repository: { kind: Repository, name: nas-primary, namespace: backups }
identity: { username: app-bundle, hostname: billing }
sources:
  - pvcSelector:
      labelSelector: { matchLabels: { backup: include } }
    sourcePathStrategy: PvcName
groupBy: VolumeGroupSnapshot
retention: { keepDaily: 14 }
"#;
    let spec: SnapshotPolicySpec = from_yaml(yaml);
    let src = &spec.sources[0];
    assert!(src.pvc.is_none());
    assert!(src.pvc_selector.is_some());
    assert_eq!(src.source_path_strategy, Some(SourcePathStrategy::PvcName));

    let json = serde_json::to_value(&spec).unwrap();
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).unwrap();
    assert_eq!(spec, reparsed);
}

#[test]
fn hook_run_job_variant_with_job_spec() {
    // RunJob embeds a full k8s-openapi JobSpec (so the struct is not Eq).
    let yaml = r#"
runJob:
  jobSpec:
    template:
      spec:
        restartPolicy: Never
        containers:
          - name: pre
            image: busybox
            command: ["sh", "-c", "echo hi"]
  timeout: 5m
  continueOnFailure: true
"#;
    let hook: Hook = from_yaml(yaml);
    assert_eq!(hook.kind_str(), "RunJob");
    match &hook {
        Hook::RunJob(j) => {
            assert!(j.continue_on_failure);
            assert_eq!(j.timeout.as_deref(), Some("5m"));
            assert_eq!(
                j.job_spec
                    .template
                    .spec
                    .as_ref()
                    .unwrap()
                    .restart_policy
                    .as_deref(),
                Some("Never")
            );
        }
        other => panic!("expected RunJob, got {}", other.kind_str()),
    }
    let json = serde_json::to_value(&hook).unwrap();
    assert!(json.get("runJob").is_some());
}

#[test]
fn hook_http_request_variant() {
    let hook: Hook = from_yaml(
        "httpRequest:\n  url: https://example/notify\n  method: POST\n  headers:\n    - name: Content-Type\n      value: application/json\n    - name: X-Api-Key\n      value: sekrit\n",
    );
    assert_eq!(hook.kind_str(), "HttpRequest");
    let v = serde_json::to_value(&hook).unwrap();
    assert_eq!(v["httpRequest"]["url"], "https://example/notify");
    assert_eq!(
        v.pointer("/httpRequest/headers/0/name")
            .and_then(|x| x.as_str()),
        Some("Content-Type")
    );
    assert_eq!(
        v.pointer("/httpRequest/headers/1/value")
            .and_then(|x| x.as_str()),
        Some("sekrit")
    );
    // Omitted headers stay off the wire (skip_serializing_if).
    let bare: Hook = from_yaml("httpRequest:\n  url: https://example/notify\n");
    let v = serde_json::to_value(&bare).unwrap();
    assert!(v.pointer("/httpRequest/headers").is_none());
}

#[test]
fn hook_unknown_variant_is_rejected() {
    let value: serde_json::Value = serde_saphyr::from_str("teleport:\n  url: x\n").unwrap();
    assert!(serde_json::from_value::<Hook>(value).is_err());
}

#[test]
fn error_handling_upload_and_suspend_roundtrip() {
    // ADR-0005 §13(b)/§13(f)/§14(e): the new policy knobs parse the cluster's
    // way, default sanely when absent, and round-trip.
    let yaml = r#"
repository: { kind: Repository, name: r }
sources: [ { pvc: { name: d } } ]
errorHandling:
  ignoreFileErrors: true
  ignoreDirErrors: false
  ignoreUnknownTypes: true
  failFast: true
upload:
  maxParallelSnapshots: 4
  maxParallelFileReads: 8
  limitMb: 100
suspend: true
"#;
    let spec: SnapshotPolicySpec = from_yaml(yaml);
    let eh = spec.error_handling.as_ref().expect("errorHandling");
    assert!(eh.ignore_file_errors);
    assert!(!eh.ignore_dir_errors);
    assert!(eh.ignore_unknown_types);
    assert!(eh.fail_fast);
    let up = spec.upload.as_ref().expect("upload");
    assert_eq!(up.max_parallel_snapshots, Some(4));
    assert_eq!(up.max_parallel_file_reads, Some(8));
    assert_eq!(up.limit_mb, Some(100));
    assert!(spec.suspend);

    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["suspend"], true);
    assert_eq!(json["errorHandling"]["ignoreFileErrors"], true);
    assert_eq!(json["errorHandling"]["failFast"], true);
    assert_eq!(json["upload"]["maxParallelSnapshots"], 4);
    assert_eq!(json["upload"]["limitMb"], 100);
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent ⇒ None / false (not serialized).
    let bare: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    assert!(bare.error_handling.is_none());
    assert!(bare.upload.is_none());
    assert!(!bare.suspend);
    let bare_json = serde_json::to_value(&bare).unwrap();
    assert!(bare_json.get("suspend").is_none());
    assert!(bare_json.get("errorHandling").is_none());
}
