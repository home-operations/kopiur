use super::*;

#[test]
fn verification_roundtrip_and_opt_in() {
    // ADR-0005 §4: verification parses the cluster's way, round-trips, and is
    // opt-in (absent ⇒ None, no behavior change).
    let yaml = r#"
repository: { kind: Repository, name: r }
sources: [ { pvc: { name: d } } ]
verification:
  quick:
    schedule: { cron: "0 4 * * *", jitter: 30m }
  deep:
    schedule: { cron: "0 5 * * 0", jitter: 1h }
    capacity: 10Gi
    storageClassName: fast-ssd
  successExpr: "stats.files > 0 && stats.errors == 0"
  verifyFilesPercent: 10
"#;
    let spec: SnapshotPolicySpec = from_yaml(yaml);
    let v = spec.verification.as_ref().expect("verification");
    let quick = v.quick.as_ref().expect("quick");
    assert_eq!(quick.schedule.as_ref().unwrap().cron, "0 4 * * *");
    let deep = v.deep.as_ref().expect("deep");
    assert_eq!(deep.schedule.cron, "0 5 * * 0");
    assert_eq!(deep.capacity.as_deref(), Some("10Gi"));
    assert_eq!(
        v.success_expr.as_deref(),
        Some("stats.files > 0 && stats.errors == 0")
    );
    assert_eq!(v.verify_files_percent, Some(10));

    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(
        json["verification"]["quick"]["schedule"]["cron"],
        "0 4 * * *"
    );
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent ⇒ None (no behavior change).
    let bare: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    assert!(bare.verification.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("verification")
            .is_none()
    );
}

#[test]
fn verification_quick_old_shape_still_decodes() {
    // GitHub #174: `verification.quick` gained a nested `schedule`. An object
    // persisted in etcd BEFORE this change carries the flat shape
    // (`quick: { cron: ... }`). It MUST still decode (serde ignores the unknown
    // `cron`/`jitter` keys) as `schedule: None` — a hard decode failure would
    // wedge the SnapshotPolicy reflector and poison admission cluster-wide. The
    // quick tier is then treated as disabled; the webhook rejects NEW old-shape
    // writes with a pointer to the move.
    let old = from_yaml::<SnapshotPolicySpec>(
        "repository: { kind: Repository, name: r }\n\
             sources: [ { pvc: { name: d } } ]\n\
             verification:\n  quick: { cron: \"0 4 * * *\", jitter: 30m }\n",
    );
    let v = old.verification.as_ref().expect("verification");
    let quick = v.quick.as_ref().expect("quick present");
    assert!(
        quick.schedule.is_none(),
        "old flat `quick: {{cron: ...}}` must decode with schedule: None (quick disabled)"
    );
}

#[test]
fn verification_quick_and_deep_tuning_knobs_roundtrip() {
    // M3 (issue #216 category sweep): quick gains `--parallel`/`--file-parallelism`/
    // `--file-queue-length`/`--max-errors`; deep gains `--parallel` (it restores
    // under the hood). All optional, absent ⇒ kopia's own default.
    let yaml = r#"
repository: { kind: Repository, name: r }
sources: [ { pvc: { name: d } } ]
verification:
  quick:
    schedule: { cron: "0 4 * * *" }
    parallel: 2
    fileParallelism: 4
    fileQueueLength: 100
    maxErrors: 1
  deep:
    schedule: { cron: "0 5 * * 0" }
    parallel: 2
"#;
    let spec: SnapshotPolicySpec = from_yaml(yaml);
    let v = spec.verification.as_ref().expect("verification");
    let quick = v.quick.as_ref().expect("quick");
    assert_eq!(quick.parallel, Some(2));
    assert_eq!(quick.file_parallelism, Some(4));
    assert_eq!(quick.file_queue_length, Some(100));
    assert_eq!(quick.max_errors, Some(1));
    let deep = v.deep.as_ref().expect("deep");
    assert_eq!(deep.parallel, Some(2));

    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["verification"]["quick"]["parallel"], 2);
    assert_eq!(json["verification"]["quick"]["fileParallelism"], 4);
    assert_eq!(json["verification"]["quick"]["fileQueueLength"], 100);
    assert_eq!(json["verification"]["quick"]["maxErrors"], 1);
    assert_eq!(json["verification"]["deep"]["parallel"], 2);
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent ⇒ None, and the keys are omitted entirely (no dormant defaults).
    let bare_yaml = r#"
repository: { kind: Repository, name: r }
sources: [ { pvc: { name: d } } ]
verification:
  quick:
    schedule: { cron: "0 4 * * *" }
  deep:
    schedule: { cron: "0 5 * * 0" }
"#;
    let bare: SnapshotPolicySpec = from_yaml(bare_yaml);
    let bv = bare.verification.as_ref().expect("verification");
    assert!(bv.quick.as_ref().unwrap().parallel.is_none());
    assert!(bv.deep.as_ref().unwrap().parallel.is_none());
    let bare_json = serde_json::to_value(&bare).expect("serialize");
    assert!(bare_json["verification"]["quick"].get("parallel").is_none());
    assert!(bare_json["verification"]["deep"].get("parallel").is_none());
}

#[test]
fn preflight_roundtrip_and_opt_in() {
    // Preflight parses the cluster's way, round-trips, and is opt-in.
    let yaml = r#"
repository: { kind: Repository, name: r }
sources: [ { pvc: { name: d } } ]
preflight:
  timeout: 10m
  checks:
    - name: maintenance-fresh
      expr: "maintenance.hasRun && maintenance.lastSuccessAgeSeconds < 604800"
      message: "maintenance must have run within 7d"
    - name: backend-up
      expr: "repository.backendReachable"
"#;
    let spec: SnapshotPolicySpec = from_yaml(yaml);
    let pf = spec.preflight.as_ref().expect("preflight");
    assert_eq!(pf.timeout.as_deref(), Some("10m"));
    assert_eq!(pf.checks.len(), 2);
    assert_eq!(pf.checks[0].name, "maintenance-fresh");
    assert_eq!(pf.checks[1].expr, "repository.backendReachable");
    assert!(pf.checks[1].message.is_none());

    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["preflight"]["checks"][0]["name"], "maintenance-fresh");
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent ⇒ None (no behavior change).
    let bare: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    assert!(bare.preflight.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("preflight")
            .is_none()
    );
}
