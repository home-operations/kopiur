use super::*;
use kopiur_api::error::ScheduleError;

#[test]
fn spec_decode_renders_the_historical_deny_text() {
    // A spec that is structurally not an object always fails to decode.
    let source = serde_json::from_str::<kopiur_api::restore::RestoreSpec>("123").unwrap_err();
    let err = AdmissionError::SpecDecode {
        kind: "Restore",
        source,
    };
    let msg = err.to_string();
    assert!(msg.starts_with("failed to decode Restore spec: "), "{msg}");
}

#[test]
fn invalid_joins_all_errors_with_semicolons() {
    let errs = vec![
        ValidationError::InvalidFieldValue {
            field: "spec.retention.daily".into(),
            reason: "must be >= 1".into(),
        },
        ValidationError::Schedule(ScheduleError::InvalidCron {
            expr: "* *".into(),
            reason: "expected five fields".into(),
        }),
    ];
    let joined = AdmissionError::Invalid(errs.clone()).to_string();
    assert!(joined.contains("; "), "{joined}");
    assert!(joined.contains(&errs[0].to_string()));
    assert!(joined.contains(&errs[1].to_string()));

    // A single-element vec renders exactly as the bare ValidationError —
    // the identity-collision / self-mirror denials must not gain a prefix.
    let one = ValidationError::Schedule(ScheduleError::InvalidCron {
        expr: "* *".into(),
        reason: "expected five fields".into(),
    });
    assert_eq!(
        AdmissionError::Invalid(vec![one.clone()]).to_string(),
        one.to_string()
    );
}

#[test]
fn tenancy_is_transparent_over_the_denial_text() {
    let denial = TenancyDenial::NotAllowed {
        consumer_namespace: "evil".into(),
        repo_name: "shared".into(),
    };
    let expected = denial.to_string();
    assert_eq!(AdmissionError::Tenancy(denial).to_string(), expected);
    assert!(expected.contains("allowedNamespaces"));
}

#[test]
fn ref_tenancy_names_which_ref_was_denied() {
    let err = AdmissionError::RefTenancy {
        field: "spec.destinationRef",
        source: TenancyDenial::NotAllowed {
            consumer_namespace: "evil".into(),
            repo_name: "offsite".into(),
        },
    };
    let msg = err.to_string();
    assert!(msg.starts_with("spec.destinationRef: "), "{msg}");
    assert!(msg.contains("allowedNamespaces"), "{msg}");
}

#[test]
fn missing_object_text_is_stable() {
    assert_eq!(
        AdmissionError::MissingObject.to_string(),
        "admission request carried no object to validate"
    );
}

#[test]
fn reason_labels_cover_every_variant() {
    // One row per constructible variant — the exhaustive match in reason()
    // plus this table means a new denial mode can't ship unlabeled.
    // (InternalPatch is absent only because SerializePatchError has no
    // public constructor; its arm is still compile-checked by reason().)
    let denial = TenancyDenial::NoConsumerNamespace;
    let cases: Vec<(AdmissionError, &str)> = vec![
        (AdmissionError::MissingObject, "missing_object"),
        (
            AdmissionError::SpecDecode {
                kind: "Snapshot",
                source: serde_json::from_str::<serde_json::Value>("{").unwrap_err(),
            },
            "spec_decode",
        ),
        (
            AdmissionError::Invalid(vec![ValidationError::InvalidFieldValue {
                field: "f".into(),
                reason: "r".into(),
            }]),
            "invalid_spec",
        ),
        (AdmissionError::Tenancy(denial), "tenancy_denied"),
        (
            AdmissionError::RefTenancy {
                field: "spec.sourceRef",
                source: TenancyDenial::NoConsumerNamespace,
            },
            "tenancy_denied",
        ),
    ];
    for (err, expected) in cases {
        assert_eq!(err.reason(), expected, "{err}");
    }
}
