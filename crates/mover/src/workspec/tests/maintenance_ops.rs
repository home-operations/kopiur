//! The maintenance op on the wire and the maintenance-owner restamp policy
//! (M6).

use super::*;

#[test]
fn maintenance_roundtrip_and_wire_shape() {
    let spec = MoverWorkSpec {
        version: 1,
        operation: Operation::Maintenance(MaintenanceOp {
            mode: kopiur_kopia::MaintenanceMode::Full,
            owner: "kopiur/prod/nas-primary".into(),
            owner_aliases: vec!["kopiur/prod-legacy/nas-primary".into()],
            takeover_policy: kopiur_api::TakeoverPolicy::Force,
        }),
        identity: ResolvedIdentity {
            username: "kopiur-maintenance".into(),
            hostname: "prod".into(),
            source_path: String::new(),
        },
        repository: DirectConnect::S3 {
            bucket: "b".into(),
            endpoint: Some("minio:9000".into()),
            prefix: None,
            region: None,
            disable_tls: true,
            disable_tls_verification: false,
            ambient_credentials: false,
            ca_bundle_pem: None,
        }
        .into(),
        target_ref: TargetRef {
            kind: "Maintenance".into(),
            ..sample_target()
        },
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    assert_eq!(spec.operation.kind_str(), "Maintenance");
    let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
    // Externally tagged: { "maintenance": { "mode": "full", "owner": ... } }.
    assert_eq!(v["operation"]["maintenance"]["mode"], "full");
    assert_eq!(
        v["operation"]["maintenance"]["owner"],
        "kopiur/prod/nas-primary"
    );
    assert_eq!(
        v["operation"]["maintenance"]["ownerAliases"][0],
        "kopiur/prod-legacy/nas-primary"
    );
    assert_eq!(v["operation"]["maintenance"]["takeoverPolicy"], "Force");
}

#[test]
fn maintenance_op_old_wire_json_without_owner_aliases_still_decodes() {
    // Pre-M6 work-spec ConfigMaps never carried `ownerAliases` at all.
    let old = r#"{"mode":"quick","owner":"kopiur/prod/nas-primary"}"#;
    let parsed: MaintenanceOp = serde_json::from_str(old).unwrap();
    assert_eq!(parsed.owner, "kopiur/prod/nas-primary");
    assert!(parsed.owner_aliases.is_empty());
    assert_eq!(parsed.takeover_policy, kopiur_api::TakeoverPolicy::Never);
}

// --- M6: maintenance-owner restamp policy (connect-to-existing self-heal) --

#[test]
fn restamp_target_skips_the_create_path_regardless_of_policy() {
    // On CREATE the owner is stamped unconditionally elsewhere; the connect
    // self-heal must never also fire, under either policy.
    for policy in [RestampPolicy::AnyStale, RestampPolicy::OwnFormatsOnly] {
        assert_eq!(
            maintenance_restamp_target(
                true,
                false,
                Some("kopiur@kopiur-prod"),
                policy,
                &[],
                "anything"
            ),
            None,
            "{policy:?}"
        );
    }
}

#[test]
fn restamp_target_skips_without_a_configured_owner() {
    // No stable owner configured (e.g. maintenance disabled) → never stamp,
    // under either policy.
    for policy in [RestampPolicy::AnyStale, RestampPolicy::OwnFormatsOnly] {
        assert_eq!(
            maintenance_restamp_target(false, false, None, policy, &[], "ephemeral@pod-xyz"),
            None,
            "{policy:?}"
        );
    }
}

/// The `{AnyStale, OwnFormatsOnly} x {empty, ==desired, alias, foreign,
/// ephemeral}` decision table (M6). `foreign x OwnFormatsOnly -> None` is the
/// anti-ping-pong regression: two clusters cluster-qualifying the SAME
/// underlying repository must never see each other's owner as "stale" and
/// re-claim it on every bootstrap connect.
#[test]
fn restamp_target_decision_table() {
    let desired = "kopiur@kopiur-east-media-nas";
    let alias_owner = "kopiur@kopiur-media-nas"; // the pre-cluster lease's owner
    let aliases = vec![alias_owner.to_string()];
    let foreign = "someone-else@their-host";
    let ephemeral = "nonroot@rustfs-kopiur-bootstrap-5trlr"; // kopia's auto-assigned pod identity

    // current == desired: never restamp, either policy (nothing to heal).
    for policy in [RestampPolicy::AnyStale, RestampPolicy::OwnFormatsOnly] {
        assert_eq!(
            maintenance_restamp_target(false, false, Some(desired), policy, &aliases, desired),
            None,
            "==desired x {policy:?}"
        );
    }

    // current empty (never-run repo): both policies heal it.
    assert_eq!(
        maintenance_restamp_target(
            false,
            false,
            Some(desired),
            RestampPolicy::AnyStale,
            &aliases,
            ""
        ),
        Some(desired),
        "empty x AnyStale"
    );
    assert_eq!(
        maintenance_restamp_target(
            false,
            false,
            Some(desired),
            RestampPolicy::OwnFormatsOnly,
            &aliases,
            ""
        ),
        Some(desired),
        "empty x OwnFormatsOnly"
    );

    // current is a recognized alias (the migration path): both policies heal it.
    assert_eq!(
        maintenance_restamp_target(
            false,
            false,
            Some(desired),
            RestampPolicy::AnyStale,
            &aliases,
            alias_owner
        ),
        Some(desired),
        "alias x AnyStale"
    );
    assert_eq!(
        maintenance_restamp_target(
            false,
            false,
            Some(desired),
            RestampPolicy::OwnFormatsOnly,
            &aliases,
            alias_owner
        ),
        Some(desired),
        "alias x OwnFormatsOnly"
    );

    // current is a genuinely foreign owner: AnyStale still clobbers it
    // (single-cluster behavior, unchanged); OwnFormatsOnly refuses — THE
    // anti-ping-pong regression test.
    assert_eq!(
        maintenance_restamp_target(
            false,
            false,
            Some(desired),
            RestampPolicy::AnyStale,
            &aliases,
            foreign
        ),
        Some(desired),
        "foreign x AnyStale"
    );
    assert_eq!(
        maintenance_restamp_target(
            false,
            false,
            Some(desired),
            RestampPolicy::OwnFormatsOnly,
            &aliases,
            foreign
        ),
        None,
        "foreign x OwnFormatsOnly (anti-ping-pong)"
    );

    // current is an ancient/ephemeral owner this operator never recognized:
    // same shape as "foreign" — AnyStale clobbers, OwnFormatsOnly refuses (a
    // one-time takeoverPolicy: Force is required to move it under this policy).
    assert_eq!(
        maintenance_restamp_target(
            false,
            false,
            Some(desired),
            RestampPolicy::AnyStale,
            &aliases,
            ephemeral
        ),
        Some(desired),
        "ephemeral x AnyStale"
    );
    assert_eq!(
        maintenance_restamp_target(
            false,
            false,
            Some(desired),
            RestampPolicy::OwnFormatsOnly,
            &aliases,
            ephemeral
        ),
        None,
        "ephemeral x OwnFormatsOnly"
    );
}
