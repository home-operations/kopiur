use super::*;

#[test]
fn restore_phase_all_covers_every_variant_uniquely() {
    // Mirrors the `SnapshotPhase` tripwire: every variant is in ALL with a
    // unique, non-empty label. A variant added without updating ALL fails
    // here (and `label`'s exhaustive match won't compile at all).
    let labels: Vec<&str> = RestorePhase::ALL.iter().map(|p| p.label()).collect();
    assert_eq!(RestorePhase::ALL.len(), 5);
    assert!(labels.iter().all(|l| !l.is_empty()));
    let mut sorted = labels.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), labels.len(), "phase labels must be unique");
    assert!(RestorePhase::ALL.contains(&RestorePhase::default()));
}

#[test]
fn restore_terminal_set_is_pinned() {
    // Driven off ALL so a new variant must be classified deliberately.
    let terminal: Vec<&str> = RestorePhase::ALL
        .iter()
        .filter(|p| p.is_terminal())
        .map(|p| p.label())
        .collect();
    assert_eq!(terminal, ["Completed", "Failed"]);
    let in_flight: Vec<&str> = RestorePhase::ALL
        .iter()
        .filter(|p| !p.is_terminal())
        .map(|p| p.label())
        .collect();
    assert_eq!(in_flight, ["Pending", "Resolving", "Restoring"]);
}

#[test]
fn on_missing_snapshot_and_phase_serialize_to_expected_strings() {
    assert_eq!(
        serde_json::to_value(OnMissingSnapshot::Fail).unwrap(),
        "Fail"
    );
    assert_eq!(
        serde_json::to_value(OnMissingSnapshot::Continue).unwrap(),
        "Continue"
    );
    assert_eq!(
        serde_json::to_value(RestorePhase::Restoring).unwrap(),
        "Restoring"
    );
    assert_eq!(
        serde_json::to_value(RestorePhase::Completed).unwrap(),
        "Completed"
    );
}

// --- #443: per-claim status ------------------------------------------

#[test]
fn restore_claim_phase_all_covers_every_variant_uniquely() {
    // Same tripwire as `RestorePhase`: every canonical variant is in ALL with
    // a unique, non-empty label. A variant added without updating ALL fails
    // here (and `label`'s exhaustive match won't compile at all).
    let labels: Vec<&str> = RestoreClaimPhase::ALL.iter().map(|p| p.label()).collect();
    assert_eq!(RestoreClaimPhase::ALL.len(), 6);
    assert!(labels.iter().all(|l| !l.is_empty()));
    let mut sorted = labels.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), labels.len(), "phase labels must be unique");
    assert!(RestoreClaimPhase::ALL.contains(&RestoreClaimPhase::default()));
}

#[test]
fn restore_claim_terminal_set_is_pinned() {
    // Driven off ALL so a new variant must be classified deliberately.
    let terminal: Vec<&str> = RestoreClaimPhase::ALL
        .iter()
        .filter(|p| p.is_terminal())
        .map(|p| p.label())
        .collect();
    assert_eq!(terminal, ["Populated", "AlreadyBound", "Failed"]);
    let in_flight: Vec<&str> = RestoreClaimPhase::ALL
        .iter()
        .filter(|p| !p.is_terminal())
        .map(|p| p.label())
        .collect();
    assert_eq!(in_flight, ["Pending", "Populating", "Rebinding"]);
    // The decode sentinel is never in ALL and never terminal.
    assert!(!RestoreClaimPhase::ALL.iter().any(|p| p.is_unknown()));
}

#[test]
fn restore_claim_phase_round_trips_and_tolerates_an_unknown_value() {
    for p in RestoreClaimPhase::ALL {
        let json = serde_json::to_value(p).expect("serialize");
        assert_eq!(json, p.label());
        let back: RestoreClaimPhase = serde_json::from_value(json).expect("decode");
        assert_eq!(&back, p);
    }
    // A phase written by a newer operator must not poison the typed watch.
    let unknown: RestoreClaimPhase =
        serde_json::from_value(serde_json::json!("Quiescing")).expect("decodes");
    assert_eq!(unknown, RestoreClaimPhase::Unknown("Quiescing".into()));
    assert!(unknown.is_unknown());
    assert!(!unknown.is_terminal());
    // …and is echoed back verbatim, so a read-modify-write never mutates it.
    assert_eq!(serde_json::to_value(&unknown).unwrap(), "Quiescing");
}

#[test]
fn restore_claim_phase_schema_publishes_only_canonical_values() {
    // `Unknown` is a decode-compat artifact, never an admissible write.
    let crd = Restore::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let phase = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["status"]["properties"]
        ["claims"]["additionalProperties"]["properties"]["phase"];
    let values: Vec<String> = phase["enum"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|v| v.as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        values,
        RestoreClaimPhase::canonical(),
        "claim phase schema must be exactly the canonical set; got {phase}"
    );
}

#[test]
fn restore_status_claims_render_as_an_additional_properties_map() {
    // The map schema is what makes N concurrent movers safe (merge-patch
    // merges map keys, replaces arrays). `additionalProperties` PRUNES unknown
    // keys, so the per-claim object must declare every field any writer sets —
    // including the mover-owned `observedAt`, which every `StatusUpdate`
    // carries and whose absence would drop the mover's whole patch.
    let crd = Restore::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let claims = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["status"]
        ["properties"]["claims"];
    assert_eq!(claims["type"], "object", "got {claims}");
    let props = claims["additionalProperties"]["properties"]
        .as_object()
        .expect("per-claim properties");
    for key in [
        "uid",
        "phase",
        "reason",
        "message",
        "sourcePath",
        "resolved",
        "pvcPrime",
        "job",
        "waitStartedAt",
        "observedAt",
        "logTail",
        "failure",
    ] {
        assert!(props.contains_key(key), "missing `{key}` in {claims}");
    }
}

#[test]
fn restore_status_claims_round_trip_through_the_apiserver_shape() {
    let status: RestoreStatus = from_yaml(
        r#"
phase: Restoring
claims:
  data-0:
    uid: 11111111-2222-3333-4444-555555555555
    phase: Populated
    reason: RestoreSucceeded
    sourcePath: /pvc/data-0
    pvcPrime: prime-1111
    job: r-populate-deadbeef
    observedAt: "2026-09-01T00:00:00Z"
    resolved:
      resolution: Snapshot
      kopiaSnapshotID: k1
  data-1:
    uid: 66666666-2222-3333-4444-555555555555
    phase: Failed
    reason: MoverJobFailed
"#,
    );
    assert_eq!(status.claims.len(), 2);
    let a = &status.claims["data-0"];
    assert_eq!(a.phase, Some(RestoreClaimPhase::Populated));
    assert_eq!(a.source_path.as_deref(), Some("/pvc/data-0"));
    assert_eq!(a.job.as_deref(), Some("r-populate-deadbeef"));
    assert_eq!(
        a.resolved
            .as_ref()
            .and_then(|r| r.kopia_snapshot_id.as_deref()),
        Some("k1")
    );
    assert_eq!(
        status.claims["data-1"].phase,
        Some(RestoreClaimPhase::Failed)
    );

    // Structural round-trip: what we serialize decodes back identically.
    let json = serde_json::to_value(&status).expect("serialize");
    let reparsed: RestoreStatus = serde_json::from_value(json).expect("reparse");
    assert_eq!(status, reparsed);

    // An empty map is omitted entirely, so a DIRECT restore's status is
    // byte-identical to what it was before #443.
    let direct = RestoreStatus::default();
    let json = serde_json::to_value(&direct).expect("serialize");
    assert!(
        json.get("claims").is_none(),
        "an empty claims map must not be written: {json}"
    );
}
