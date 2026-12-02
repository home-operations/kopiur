use super::*;

// --- PvcAccessMode: closed schema, graceful legacy decode ---

#[test]
fn pvc_access_mode_schema_lists_only_canonical_values() {
    // `Unknown` is a decode-compat artifact for legacy stored data and must NEVER
    // be admissible: the schema enum is exactly the four canonical k8s strings.
    let schema = schemars::schema_for!(PvcAccessMode);
    let json = serde_json::to_value(&schema).unwrap();
    assert_eq!(
        json["enum"],
        serde_json::json!([
            "ReadWriteOnce",
            "ReadOnlyMany",
            "ReadWriteMany",
            "ReadWriteOncePod"
        ]),
        "schema enum must be exactly the canonical set; got {json}"
    );
    assert_eq!(json["type"], "string", "got {json}");
}

#[test]
fn pvc_access_mode_parse_and_mode_str_are_inverse_on_canonical() {
    for s in PvcAccessMode::CANONICAL {
        let parsed = PvcAccessMode::parse(s).expect("canonical value must parse");
        assert!(!matches!(parsed, PvcAccessMode::Unknown(_)));
        assert_eq!(parsed.mode_str(), s);
    }
    // Case matters (k8s wire strings are exact) — shorthand/typos don't parse.
    assert_eq!(PvcAccessMode::parse("rwo"), None);
    assert_eq!(PvcAccessMode::parse("readwriteonce"), None);
}

#[test]
fn pvc_access_mode_legacy_value_decodes_to_unknown_and_roundtrips() {
    // The load-bearing property: a bogus stored string must DECODE (a serde error
    // here would poison the typed watch stream for the whole Kind) and must
    // re-serialize unchanged, so a read-modify-write never mutates legacy data.
    let m: PvcAccessMode = serde_json::from_value(serde_json::json!("ReadWriteOnze")).unwrap();
    assert_eq!(m, PvcAccessMode::Unknown("ReadWriteOnze".into()));
    assert_eq!(m.mode_str(), "ReadWriteOnze");
    assert_eq!(serde_json::to_value(&m).unwrap(), "ReadWriteOnze");
}

#[test]
fn failure_block_roundtrips_with_op_via_the_api_server_path() {
    // YAML → JSON → typed (the cluster's decode path — never YAML direct).
    let fb: FailureBlock = crate::testutil::from_yaml(
        r#"
kopiaErrorClass: RepositoryUnavailable
message: "repository connect failed"
stderrTail: "dial tcp: connection refused"
exitCode: 1
retryRecommended: true
op: repository connect
"#,
    );
    assert_eq!(fb.kopia_error_class, "RepositoryUnavailable");
    assert_eq!(fb.op.as_deref(), Some("repository connect"));
    // Structural round-trip: serialize → reparse must be identical, and the
    // wire field name must be the camelCase `op` the CRD schema declares.
    let v = serde_json::to_value(&fb).unwrap();
    assert_eq!(v["op"], "repository connect");
    let back: FailureBlock = serde_json::from_value(v).unwrap();
    assert_eq!(back, fb);
}

#[test]
fn failure_block_op_absent_stays_none_and_is_omitted_when_none() {
    // Every pre-M2 status block in the wild lacks `op`: it must decode to None
    // (no default-materialized value) …
    let fb: FailureBlock = crate::testutil::from_yaml(
        r#"
kopiaErrorClass: NotFound
message: "no such file or directory"
retryRecommended: false
"#,
    );
    assert_eq!(fb.op, None);
    // … and a None must serialize to NOTHING (skip_serializing_if), so a
    // re-PATCH of an old block can never write an explicit null.
    let v = serde_json::to_value(&fb).unwrap();
    assert!(v.get("op").is_none(), "op: None must be omitted, got {v}");
}

// --- phase-enum `Unknown` decode fallback (M2, #359 version-skew class) ------

/// Assert the full `phase_serde!` contract for one phase enum:
/// every canonical variant round-trips as a bare string via `label()`, an
/// unrecognized string decodes to `Unknown` (never a serde error that would
/// poison the typed watch/list for the whole Kind) and re-serializes verbatim,
/// and `ALL`/`canonical()` never leak `Unknown` into the CRD schema's value set.
fn assert_phase_contract<P>(unknown_wire: &str)
where
    P: PhaseLabel + serde::Serialize + serde::de::DeserializeOwned + std::fmt::Debug,
{
    for variant in P::ALL {
        let wire = serde_json::to_value(variant).unwrap();
        assert_eq!(
            wire,
            variant.label(),
            "{variant:?} must serialize to label()"
        );
        let back: P = serde_json::from_value(wire).unwrap();
        assert_eq!(&back, variant, "{variant:?} must round-trip");
        assert_eq!(P::parse(variant.label()).as_ref(), Some(variant));
    }
    // The schema's value set is exactly ALL's labels — `Unknown` is never in it.
    let canonical = P::canonical();
    assert_eq!(canonical.len(), P::ALL.len());
    assert!(!canonical.contains(&unknown_wire));

    // A phase written by a NEWER operator decodes instead of erroring…
    let decoded: P = serde_json::from_value(serde_json::json!(unknown_wire)).unwrap();
    assert_eq!(decoded, P::unknown(unknown_wire.to_string()));
    // …echoes the stored value verbatim (so a read-modify-write never mutates
    // a phase this build does not understand)…
    assert_eq!(decoded.label(), unknown_wire);
    assert_eq!(serde_json::to_value(&decoded).unwrap(), unknown_wire);
    // …and is NOT parseable as a canonical value.
    assert!(P::parse(unknown_wire).is_none());
    // Not in ALL: the metric label domain and the schema enum stay canonical.
    assert!(!P::ALL.contains(&decoded));
}

#[test]
fn every_phase_enum_decodes_an_unknown_string_instead_of_erroring() {
    use crate::maintenance::ManualRunPhase;
    use crate::repository::RepositoryPhase;
    use crate::repository_replication::RepositoryReplicationPhase;
    use crate::{RestorePhase, SnapshotPhase};

    assert_phase_contract::<SnapshotPhase>("Quiescing");
    assert_phase_contract::<RestorePhase>("Staging");
    assert_phase_contract::<RepositoryPhase>("Upgrading");
    assert_phase_contract::<RepositoryReplicationPhase>("Verifying");
    assert_phase_contract::<ManualRunPhase>("Queued");
    assert_phase_contract::<ReplicationManualRunPhase>("Queued");
}

#[test]
fn unknown_phase_is_never_terminal() {
    use crate::{RestorePhase, SnapshotPhase};
    // The conservative surface-it policy: a phase this build cannot interpret
    // must never be reported as finished work, or a newer operator's in-flight
    // (or wedged) object goes invisible to an older CLI — exactly the silent
    // green #359 is about.
    assert!(!SnapshotPhase::Unknown("Quiescing".into()).is_terminal());
    assert!(!RestorePhase::Unknown("Staging".into()).is_terminal());
    // Canonical terminals are unaffected.
    assert!(SnapshotPhase::Succeeded.is_terminal());
    assert!(RestorePhase::Completed.is_terminal());
}

#[test]
fn a_snapshot_cr_with_a_future_phase_still_decodes_whole() {
    use crate::testutil::from_yaml;
    use crate::{Snapshot, SnapshotPhase};
    // The regression this exists for: ONE object written by a newer operator
    // must not fail the typed `list()`/watch for every other Snapshot. Parsed
    // the cluster's way (YAML -> serde_json::Value -> typed).
    let s: Snapshot = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: nightly-1
  namespace: apps
spec:
  policyRef:
    name: nightly
status:
  phase: Quiescing
  observedGeneration: 4
"#,
    );
    let phase = s.status.as_ref().unwrap().phase.clone().unwrap();
    assert_eq!(phase, SnapshotPhase::Unknown("Quiescing".into()));
    // The rest of the status survived — the fallback is a decode nicety, not a
    // whole-object bail-out.
    assert_eq!(s.status.as_ref().unwrap().observed_generation, Some(4));
    // Re-serializing the status writes the phase back BYTE-IDENTICAL, so an
    // older operator's read-modify-write cannot downgrade the newer value.
    let round = serde_json::to_value(&s.status).unwrap();
    assert_eq!(round["phase"], "Quiescing");
}

#[test]
fn a_restore_cr_with_a_future_phase_still_decodes_whole() {
    use crate::testutil::from_yaml;
    use crate::{Restore, RestorePhase};
    let r: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata:
  name: r1
  namespace: apps
spec:
  repository:
    name: nas
  source:
    snapshotRef:
      name: nightly-1
  target:
    pvcRef:
      name: data
status:
  phase: Staging
"#,
    );
    assert_eq!(
        r.status.as_ref().unwrap().phase,
        Some(RestorePhase::Unknown("Staging".into()))
    );
}
