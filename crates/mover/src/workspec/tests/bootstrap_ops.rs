//! The bootstrap-repository op on the wire: the prefilter, the create
//! block (#435), probe-only, and the snapshot-count test hook (#476).

use super::*;

#[test]
fn bootstrap_repository_roundtrip_and_wire_shape() {
    let spec = MoverWorkSpec {
        version: 1,
        operation: Operation::BootstrapRepository(BootstrapRepositoryOp {
            auto_create: true,
            create_block: None,
            pinned_unique_id: None,
            create_via_reinit_ack: false,
            scan_catalog: true,
            probe_only: false,
            create_options: Default::default(),
            epoch_parameters: Default::default(),
            blob_retention: None,
            maintenance_owner: Some("kopiur@kopiur-ns-repo".into()),
            catalog_foreign_prefilter_cluster: Some("east".into()),
            restamp_policy: RestampPolicy::OwnFormatsOnly,
            maintenance_owner_aliases: vec!["kopiur@kopiur-ns-repo-legacy".into()],
            read_only: true,
            seed: None,
            max_returned_snapshots: None,
        }),
        identity: sample_identity(),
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
            kind: "Repository".into(),
            ..sample_target()
        },
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    assert_eq!(spec.operation.kind_str(), "BootstrapRepository");
    let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
    // Externally tagged: { "bootstrapRepository": { "autoCreate": true, ... } }.
    assert_eq!(v["operation"]["bootstrapRepository"]["autoCreate"], true);
    assert_eq!(v["operation"]["bootstrapRepository"]["scanCatalog"], true);
    assert_eq!(
        v["operation"]["bootstrapRepository"]["catalogForeignPrefilterCluster"],
        "east"
    );
    assert_eq!(
        v["operation"]["bootstrapRepository"]["restampPolicy"],
        "ownFormatsOnly"
    );
    assert_eq!(
        v["operation"]["bootstrapRepository"]["maintenanceOwnerAliases"][0],
        "kopiur@kopiur-ns-repo-legacy"
    );
    assert_eq!(v["operation"]["bootstrapRepository"]["readOnly"], true);
    // S3 disable-tls flows on the wire (camelCase, omitted when false).
    assert_eq!(v["repository"]["s3"]["disableTls"], true);
    assert!(
        v["repository"]["s3"]
            .get("disableTlsVerification")
            .is_none()
    );
}

#[test]
fn bootstrap_repository_old_wire_json_without_the_prefilter_field_still_decodes() {
    // Pre-M4 work-spec ConfigMaps never carried this key at all — a controller
    // upgraded ahead of a mover (or vice versa) must not wedge.
    let old = r#"{"autoCreate":true,"scanCatalog":true}"#;
    let parsed: BootstrapRepositoryOp = serde_json::from_str(old).unwrap();
    assert!(parsed.auto_create);
    assert!(parsed.scan_catalog);
    assert!(parsed.maintenance_owner.is_none());
    assert!(parsed.catalog_foreign_prefilter_cluster.is_none());
    // M6 compat: pre-M6 work specs never carried these keys either — they must
    // decode to the pre-M6 behavior (AnyStale, no aliases, read-write connect).
    assert_eq!(parsed.restamp_policy, RestampPolicy::AnyStale);
    assert!(parsed.maintenance_owner_aliases.is_empty());
    assert!(!parsed.read_only);
    // #258 compat: a work spec written before spec.parameters existed carries no
    // epochParameters key, and must decode to "declare nothing" — NOT to a set of
    // defaults that would then be applied to the repository.
    assert!(parsed.epoch_parameters.is_empty());
}

#[test]
fn bootstrap_repository_new_wire_json_round_trips_to_old_shape_when_unset() {
    // New→old direction: when the M6 fields are at their defaults, they must
    // not appear on the wire at all, so an OLD mover (that has never heard of
    // them) still parses the JSON a NEW controller writes.
    let op = BootstrapRepositoryOp {
        auto_create: true,
        create_block: None,
        pinned_unique_id: None,
        create_via_reinit_ack: false,
        scan_catalog: true,
        probe_only: false,
        create_options: Default::default(),
        epoch_parameters: Default::default(),
        blob_retention: None,
        maintenance_owner: None,
        catalog_foreign_prefilter_cluster: None,
        restamp_policy: RestampPolicy::AnyStale,
        maintenance_owner_aliases: Vec::new(),
        read_only: false,
        seed: None,
        max_returned_snapshots: None,
    };
    let v = serde_json::to_value(&op).unwrap();
    assert!(v.get("maintenanceOwnerAliases").is_none());
    assert!(v.get("readOnly").is_none());
    // #258: same contract. A repository that declares no spec.parameters must put no
    // epochParameters key on the wire at all.
    assert!(v.get("epochParameters").is_none());
    // restampPolicy has no `skip_serializing_if` (it's not carried as absent
    // vs. present the way an Option/Vec is) — it always serializes, but at its
    // default value, which an old mover that has never heard of the key
    // would simply never read (it decodes what it recognizes and ignores the
    // rest), so this is still forward/backward compatible in practice.
    assert_eq!(v["restampPolicy"], "anyStale");
    // #435: same contract for the two block-reason fields.
    assert!(v.get("createBlock").is_none());
    assert!(v.get("pinnedUniqueId").is_none());
}

/// #435: the two new fields ride the wire in the externally-tagged shape, and
/// their absence decodes to "the pre-#435 reading" (`None` ⇒ SpecDisabled), so a
/// mover/controller version skew can never turn a spec opt-out into a wiped-backend
/// story or vice versa.
#[test]
fn bootstrap_create_block_round_trips_and_defaults_off_for_old_work_specs() {
    use super::CreateBlock;

    let mut op = BootstrapRepositoryOp {
        auto_create: false,
        create_block: Some(CreateBlock::OnceReadyPinned {
            also_spec_disabled: false,
        }),
        pinned_unique_id: Some("U1".into()),
        create_via_reinit_ack: false,
        scan_catalog: true,
        probe_only: false,
        create_options: Default::default(),
        epoch_parameters: Default::default(),
        blob_retention: None,
        maintenance_owner: None,
        catalog_foreign_prefilter_cluster: None,
        restamp_policy: RestampPolicy::AnyStale,
        maintenance_owner_aliases: Vec::new(),
        read_only: false,
        seed: None,
        max_returned_snapshots: None,
    };
    let v = serde_json::to_value(&op).unwrap();
    // Externally tagged (CLAUDE.md rule 1): the variant is the key. The
    // `also_spec_disabled: false` default is elided, so the common case is the
    // smallest possible payload.
    assert!(v["createBlock"]["onceReadyPinned"].is_object());
    assert!(v["createBlock"]["onceReadyPinned"]["alsoSpecDisabled"].is_null());
    assert_eq!(v["pinnedUniqueId"], "U1");
    assert_eq!(
        serde_json::from_value::<BootstrapRepositoryOp>(v).unwrap(),
        op
    );

    // Both blocked: the flag DOES ride the wire, because the mover's message
    // needs it to name both fixes at once.
    op.create_block = Some(CreateBlock::OnceReadyPinned {
        also_spec_disabled: true,
    });
    let v = serde_json::to_value(&op).unwrap();
    assert_eq!(
        v["createBlock"]["onceReadyPinned"]["alsoSpecDisabled"],
        true
    );
    assert_eq!(
        serde_json::from_value::<BootstrapRepositoryOp>(v).unwrap(),
        op
    );

    // The unit variant is a bare string.
    op.create_block = Some(CreateBlock::SpecDisabled);
    op.pinned_unique_id = None;
    let v = serde_json::to_value(&op).unwrap();
    assert_eq!(v["createBlock"], "specDisabled");
    assert_eq!(
        serde_json::from_value::<BootstrapRepositoryOp>(v).unwrap(),
        op
    );

    // Old controller: no key at all ⇒ `None`, which `bootstrap_declined` reads
    // as the historical spec-opt-out message.
    let old: BootstrapRepositoryOp = serde_json::from_value(serde_json::json!({
        "autoCreate": false,
        "scanCatalog": true,
    }))
    .unwrap();
    assert!(old.create_block.is_none());
    assert!(old.pinned_unique_id.is_none());
    // …and no `createViaReinitAck` ⇒ the plain first-bootstrap grant (wave 2,
    // finding 1b): an old controller never granted create via an ack.
    assert!(!old.create_via_reinit_ack);

    // The acked grant rides the wire only when set, so an ordinary bootstrap's
    // payload is byte-identical to pre-wave-2 — and an old mover that has never
    // heard of the key still parses what a new controller writes.
    op.auto_create = true;
    op.create_block = None;
    op.create_via_reinit_ack = true;
    let v = serde_json::to_value(&op).unwrap();
    assert_eq!(v["createViaReinitAck"], true);
    assert_eq!(
        serde_json::from_value::<BootstrapRepositoryOp>(v).unwrap(),
        op
    );
    op.create_via_reinit_ack = false;
    let v = serde_json::to_value(&op).unwrap();
    assert!(v.get("createViaReinitAck").is_none(), "{v}");
}

#[test]
fn probe_only_defaults_off_for_old_work_specs() {
    // #414 graceful decode: a work spec written by a controller that predates
    // `probe_only` decodes to `false` — the full (listing) bootstrap, the old
    // behavior. Only a NEW controller ever arms the flag, so version skew can
    // never skip a listing the controller expected to consume.
    let parsed: BootstrapRepositoryOp = serde_json::from_value(serde_json::json!({
        "autoCreate": true,
        "scanCatalog": true,
    }))
    .expect("old wire shape must decode");
    assert!(!parsed.probe_only);
    assert!(parsed.scan_catalog);
    // And the flag round-trips when set.
    let armed: BootstrapRepositoryOp = serde_json::from_value(serde_json::json!({
        "autoCreate": false,
        "scanCatalog": true,
        "probeOnly": true,
    }))
    .expect("probeOnly wire shape must decode");
    assert!(armed.probe_only);
}

/// #476: the hidden `max_returned_snapshots` test hook is absent on every
/// ordinary work spec (old and new), and round-trips when the controller's
/// hidden e2e env arms it.
#[test]
fn bootstrap_max_returned_snapshots_hook_defaults_absent_and_round_trips() {
    let old = r#"{"autoCreate":true,"scanCatalog":true}"#;
    let parsed: BootstrapRepositoryOp = serde_json::from_str(old).unwrap();
    assert_eq!(parsed.max_returned_snapshots, None);
    let v = serde_json::to_value(&parsed).unwrap();
    assert!(
        v.get("maxReturnedSnapshots").is_none(),
        "unset hook must not reach the wire"
    );

    let armed = BootstrapRepositoryOp {
        max_returned_snapshots: Some(2),
        ..parsed
    };
    let v = serde_json::to_value(&armed).unwrap();
    assert_eq!(v["maxReturnedSnapshots"], 2);
    assert_eq!(
        serde_json::from_value::<BootstrapRepositoryOp>(v).unwrap(),
        armed
    );
}
