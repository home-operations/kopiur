use super::*;

#[test]
fn health_threshold_parses_and_resolver_honors_default_and_disable() {
    // Absent spec.health → default threshold.
    let bare: RepositorySpec = from_yaml(
        r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s } }
"#,
    );
    assert!(bare.health.is_none());
    assert_eq!(
        resolve_index_blob_warn_threshold(bare.health.as_ref()),
        crate::consts::DEFAULT_INDEX_BLOB_WARN_THRESHOLD
    );

    // Explicit override parses the cluster's way and resolves verbatim.
    let tuned: RepositorySpec = from_yaml(
        r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s } }
health:
  indexBlobWarnThreshold: 250
"#,
    );
    assert_eq!(
        resolve_index_blob_warn_threshold(tuned.health.as_ref()),
        250
    );

    // 0 is the disable sentinel (not "fall back to default").
    let disabled: RepositorySpec = from_yaml(
        r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s } }
health:
  indexBlobWarnThreshold: 0
"#,
    );
    assert_eq!(
        resolve_index_blob_warn_threshold(disabled.health.as_ref()),
        0
    );
}

#[test]
fn health_probe_helpers_default_and_parse() {
    use crate::consts::{DEFAULT_HEALTH_PROBE_FAILURE_THRESHOLD, DEFAULT_HEALTH_PROBE_INTERVAL};
    // Absent spec / absent probe ⇒ ENABLED (#345: the probe is default-on;
    // this resolver — not the nested schema default, which cannot fire when
    // the parent object is absent — is the load-bearing default), with the
    // interval/threshold defaults.
    assert!(RepositoryHealthProbeSpec::enabled(None));
    assert_eq!(
        RepositoryHealthProbeSpec::effective_interval(None),
        DEFAULT_HEALTH_PROBE_INTERVAL
    );
    assert_eq!(
        RepositoryHealthProbeSpec::effective_failure_threshold(None),
        DEFAULT_HEALTH_PROBE_FAILURE_THRESHOLD
    );
    assert_eq!(
        RepositoryHealthProbeSpec::effective_on_failure(None),
        ProbeOnFailure::Degrade,
        "absent onFailure must resolve to the breaker default"
    );

    // A present-but-empty probe object resolves identically (the `Option`
    // layers must agree with the absent-parent path).
    let empty = RepositoryHealthSpec {
        probe: Some(RepositoryHealthProbeSpec::default()),
        ..Default::default()
    };
    assert!(RepositoryHealthProbeSpec::enabled(Some(&empty)));
    assert_eq!(
        RepositoryHealthProbeSpec::effective_on_failure(Some(&empty)),
        ProbeOnFailure::Degrade
    );

    // Parses Go-duration string from the wire, NOT a {secs,nanos} object.
    let spec: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             health:\n  probe:\n    enabled: true\n    interval: 45m\n    failureThreshold: 5\n",
    );
    assert!(RepositoryHealthProbeSpec::enabled(spec.health.as_ref()));
    assert_eq!(
        RepositoryHealthProbeSpec::effective_interval(spec.health.as_ref()),
        std::time::Duration::from_secs(45 * 60)
    );
    assert_eq!(
        RepositoryHealthProbeSpec::effective_failure_threshold(spec.health.as_ref()),
        5
    );

    // An explicit `enabled: false` is THE opt-out: it resolves false and
    // SURVIVES serialization (an Option<bool> elides only None — eliding
    // false would silently re-enable the probe on the next round-trip).
    let disabled: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             health:\n  probe:\n    enabled: false\n    interval: 1h\n",
    );
    assert!(!RepositoryHealthProbeSpec::enabled(
        disabled.health.as_ref()
    ));
    let json = serde_json::to_value(&disabled).unwrap();
    assert_eq!(
        json["health"]["probe"]["enabled"],
        serde_json::json!(false),
        "enabled: false must survive serialization"
    );
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(disabled, reparsed);
    assert!(!RepositoryHealthProbeSpec::enabled(
        reparsed.health.as_ref()
    ));

    // Absent `enabled` inside a present probe stays None and is elided.
    let tuned_only: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             health:\n  probe:\n    interval: 1h\n",
    );
    assert!(RepositoryHealthProbeSpec::enabled(
        tuned_only.health.as_ref()
    ));
    assert!(
        serde_json::to_value(&tuned_only).unwrap()["health"]["probe"]
            .get("enabled")
            .is_none(),
        "absent enabled must be elided (no stored-object churn)"
    );
}

#[test]
fn probe_on_failure_round_trips_and_rejects_unknown_variants() {
    // Explicit `Alert` parses the cluster's way and round-trips as a string.
    let alert: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             health:\n  probe:\n    onFailure: Alert\n",
    );
    assert_eq!(
        RepositoryHealthProbeSpec::effective_on_failure(alert.health.as_ref()),
        ProbeOnFailure::Alert
    );
    let json = serde_json::to_value(&alert).unwrap();
    assert_eq!(json["health"]["probe"]["onFailure"], "Alert");
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(alert, reparsed);

    // Explicit `Degrade` round-trips too.
    let degrade: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             health:\n  probe:\n    onFailure: Degrade\n",
    );
    assert_eq!(
        serde_json::to_value(&degrade).unwrap()["health"]["probe"]["onFailure"],
        "Degrade"
    );

    // Absent onFailure stays None (elided; the resolver supplies Degrade).
    let absent: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             health:\n  probe:\n    enabled: true\n",
    );
    assert!(
        serde_json::to_value(&absent).unwrap()["health"]["probe"]
            .get("onFailure")
            .is_none(),
        "absent onFailure must be elided"
    );
    assert_eq!(
        RepositoryHealthProbeSpec::effective_on_failure(absent.health.as_ref()),
        ProbeOnFailure::Degrade
    );

    // Unknown variant is rejected at decode (the closed enum IS the
    // validator; the CRD schema enforces the same set at admission).
    let v: serde_json::Value = serde_saphyr::from_str(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             health:\n  probe:\n    onFailure: Recreate\n",
    )
    .unwrap();
    assert!(
        serde_json::from_value::<RepositorySpec>(v).is_err(),
        "unknown onFailure variant must be rejected"
    );
}
