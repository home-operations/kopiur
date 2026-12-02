use super::*;

#[test]
fn mode_suspend_and_ecc_roundtrip() {
    // ADR-0005 §11/§14(e)/§13(a): mode, suspend, and create.ecc parse the
    // cluster's way and round-trip.
    let yaml = r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s } }
create:
  enabled: true
  encryption: AES256-GCM-HMAC-SHA256
  ecc:
    algorithm: REED-SOLOMON-CRC32
    overheadPercent: 2
mode: ReadOnly
suspend: true
"#;
    let spec: RepositorySpec = from_yaml(yaml);
    assert_eq!(spec.mode, RepositoryMode::ReadOnly);
    assert!(!spec.mode.allows_writes());
    assert!(spec.suspend);
    let ecc = spec.create.as_ref().unwrap().ecc.as_ref().expect("ecc");
    assert_eq!(ecc.algorithm.as_deref(), Some("REED-SOLOMON-CRC32"));
    assert_eq!(ecc.overhead_percent, Some(2));

    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["mode"], "ReadOnly");
    assert_eq!(json["suspend"], true);
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn bootstrap_failure_policy_round_trips() {
    let spec: RepositorySpec = from_yaml(
        r#"
backend: { rclone: { remotePath: "mydrive:backups", startupTimeout: 2m } }
encryption: { passwordSecretRef: { name: s } }
bootstrap:
  failurePolicy:
    activeDeadlineSeconds: 600
    backoffLimit: 1
"#,
    );
    let fp = spec
        .bootstrap
        .as_ref()
        .and_then(|b| b.failure_policy.as_ref())
        .expect("bootstrap.failurePolicy");
    assert_eq!(fp.active_deadline_seconds, Some(600));
    assert_eq!(fp.backoff_limit, Some(1));
    // Absent bootstrap stays None.
    let bare: RepositorySpec = from_yaml(
        r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s } }
"#,
    );
    assert!(bare.bootstrap.is_none());
}

#[test]
fn schedule_defaults_jitter_round_trips() {
    let head = "backend: { filesystem: { path: /repo } }\n\
                    encryption: { passwordSecretRef: { name: s } }\n";
    let spec: RepositorySpec = from_yaml(&format!(
        "{head}scheduleDefaults:\n  timezone: America/Chicago\n  jitter: 10m\n"
    ));
    let sd = spec.schedule_defaults.as_ref().expect("scheduleDefaults");
    assert_eq!(sd.jitter.as_deref(), Some("10m"));
    assert_eq!(sd.timezone.as_deref(), Some("America/Chicago"));
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["scheduleDefaults"]["jitter"], "10m");
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // A jitter-only scheduleDefaults is legal (the two knobs are independent).
    let jitter_only: RepositorySpec =
        from_yaml(&format!("{head}scheduleDefaults:\n  jitter: 1h\n"));
    let sd = jitter_only
        .schedule_defaults
        .as_ref()
        .expect("scheduleDefaults");
    assert_eq!(sd.jitter.as_deref(), Some("1h"));
    assert!(sd.timezone.is_none());
    assert!(
        serde_json::to_value(&jitter_only).unwrap()["scheduleDefaults"]
            .get("timezone")
            .is_none(),
        "absent timezone must be elided"
    );
}

#[test]
fn mover_defaults_pod_metadata_round_trips() {
    let spec: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             moverDefaults:\n\
             \x20 podLabels:\n\
             \x20   kueue.x-k8s.io/queue-name: backups\n\
             \x20   team: platform\n\
             \x20 podAnnotations:\n\
             \x20   sidecar.istio.io/inject: \"false\"\n",
    );
    let md = spec.mover_defaults.as_ref().expect("moverDefaults");
    let labels = md.pod_labels.as_ref().expect("podLabels");
    assert_eq!(labels.len(), 2);
    assert_eq!(
        labels.get("kueue.x-k8s.io/queue-name").map(String::as_str),
        Some("backups")
    );
    assert_eq!(labels.get("team").map(String::as_str), Some("platform"));
    assert_eq!(
        md.pod_annotations
            .as_ref()
            .and_then(|m| m.get("sidecar.istio.io/inject"))
            .map(String::as_str),
        Some("false")
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["moverDefaults"]["podLabels"]["team"], "platform");
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent stays absent and is elided on both keys.
    let bare: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             moverDefaults: { ttlSecondsAfterFinished: 60 }\n",
    );
    let md = bare.mover_defaults.as_ref().expect("moverDefaults");
    assert!(md.pod_labels.is_none() && md.pod_annotations.is_none());
    let json = serde_json::to_value(&bare).unwrap();
    assert!(json["moverDefaults"].get("podLabels").is_none());
    assert!(json["moverDefaults"].get("podAnnotations").is_none());
}

#[test]
fn schedule_defaults_timezone_round_trips() {
    let spec: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             scheduleDefaults:\n  timezone: America/New_York\n",
    );
    assert_eq!(
        spec.schedule_defaults
            .as_ref()
            .and_then(|d| d.timezone.as_deref()),
        Some("America/New_York")
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["scheduleDefaults"]["timezone"], "America/New_York");
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent scheduleDefaults stays None and is elided (no stored-object churn).
    let bare: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n",
    );
    assert!(bare.schedule_defaults.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("scheduleDefaults")
            .is_none(),
        "absent scheduleDefaults must be elided"
    );
}

#[test]
fn identity_defaults_cluster_round_trips_on_repository() {
    // M5: `RepositorySpec.identityDefaults` mirrors `ClusterRepositorySpec`'s
    // field of the same name — same shape, same round-trip behavior (see
    // `cluster_repository::tests::identity_defaults_cluster_round_trips`).
    let spec: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             identityDefaults:\n  cluster: east\n  hostnameExpr: namespace\n",
    );
    let id = spec.identity_defaults.as_ref().expect("identityDefaults");
    assert_eq!(id.cluster.as_deref(), Some("east"));
    assert_eq!(id.hostname_expr.as_deref(), Some("namespace"));
    assert!(id.username_expr.is_none());

    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["identityDefaults"]["cluster"], "east");
    assert_eq!(json["identityDefaults"]["hostnameExpr"], "namespace");
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent identityDefaults stays None and is elided (no stored-object churn).
    let bare: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n",
    );
    assert!(bare.identity_defaults.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("identityDefaults")
            .is_none(),
        "absent identityDefaults must be elided"
    );
}
