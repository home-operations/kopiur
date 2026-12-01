use super::*;

#[test]
fn resolved_policy_single_repo_status_wire_is_byte_identical() {
    // Golden: a single-repo policy's ResolvedPolicy serializes EXACTLY as
    // it did before `repositories` existed — the empty vec is elided — so
    // stored single-repo statuses round-trip byte-identically.
    let resolved = ResolvedPolicy {
        identity: Some(crate::common::ResolvedIdentity {
            username: "pg".into(),
            hostname: "billing".into(),
            source_path: Some("/pvc/data".into()),
        }),
        sources: vec![ResolvedPolicySource {
            pvc: Some("billing/data".into()),
            source_path: Some("/pvc/data".into()),
        }],
        repositories: vec![],
    };
    let wire = serde_json::to_value(&resolved).expect("serializes");
    assert_eq!(
        wire,
        serde_json::json!({
            "identity": {
                "username": "pg",
                "hostname": "billing",
                "sourcePath": "/pvc/data",
            },
            "sources": [ { "pvc": "billing/data", "sourcePath": "/pvc/data" } ],
        })
    );

    // …and a pre-feature stored status (no `repositories` key) decodes to
    // the empty vec, not an error.
    let decoded: ResolvedPolicy = serde_json::from_value(wire).expect("decodes");
    assert!(decoded.repositories.is_empty());
}

#[test]
fn resolved_policy_per_repo_entries_round_trip() {
    let resolved = ResolvedPolicy {
        identity: None,
        sources: vec![],
        repositories: vec![
            ResolvedPolicyRepository {
                repository: RepositoryRef {
                    kind: RepositoryKind::Repository,
                    name: "nas".into(),
                    namespace: None,
                },
                identity: Some(crate::common::ResolvedIdentity {
                    username: "pg".into(),
                    hostname: "billing".into(),
                    source_path: None,
                }),
            },
            ResolvedPolicyRepository {
                repository: RepositoryRef {
                    kind: RepositoryKind::ClusterRepository,
                    name: "offsite".into(),
                    namespace: None,
                },
                // Unresolvable member: entry present, identity elided.
                identity: None,
            },
        ],
    };
    let wire = serde_json::to_value(&resolved).expect("serializes");
    assert_eq!(
        wire,
        serde_json::json!({
            "repositories": [
                {
                    "repository": { "kind": "Repository", "name": "nas" },
                    "identity": { "username": "pg", "hostname": "billing" },
                },
                { "repository": { "kind": "ClusterRepository", "name": "offsite" } },
            ],
        })
    );
    let decoded: ResolvedPolicy = serde_json::from_value(wire).expect("decodes");
    assert_eq!(decoded, resolved);
}

#[test]
fn status_verification_fields_elide_when_empty_and_roundtrip() {
    // The golden-byte contract for every new Vec/map status field (#368):
    // an empty `verification` / `verificationStamps` / absent
    // `repositorySummary` must emit NOTHING, so a single-repo policy's
    // status wire is byte-identical to pre-feature operators.
    let bare = SnapshotPolicyStatus::default();
    let json = serde_json::to_value(&bare).expect("serialize");
    assert!(json.get("verification").is_none(), "empty vec must elide");
    assert!(
        json.get("verificationStamps").is_none(),
        "empty map must elide"
    );
    assert!(
        json.get("repositorySummary").is_none(),
        "absent summary must elide"
    );

    // Populated: parse the cluster's way and round-trip.
    let status: SnapshotPolicyStatus = serde_json::from_value(serde_json::json!({
        "lastVerified": "2026-08-01T00:00:00Z",
        "repositorySummary": "nas, offsite",
        "verification": [
            {
                "repository": { "kind": "Repository", "name": "nas", "namespace": "backups" },
                "lastVerified": "2026-08-01T00:00:00Z"
            },
            { "repository": { "kind": "ClusterRepository", "name": "offsite" } }
        ],
        "verificationStamps": {
            "Repository/backups/nas": "2026-08-01T00:00:00Z"
        }
    }))
    .expect("status parses");
    assert_eq!(status.verification.len(), 2);
    assert_eq!(
        status.verification[0].last_verified.as_deref(),
        Some("2026-08-01T00:00:00Z")
    );
    assert!(status.verification[1].last_verified.is_none());
    assert_eq!(
        status
            .verification_stamps
            .get("Repository/backups/nas")
            .map(String::as_str),
        Some("2026-08-01T00:00:00Z")
    );
    let out = serde_json::to_value(&status).expect("serialize");
    assert_eq!(
        out["verification"][0]["repository"]["name"], "nas",
        "camelCase wire shape"
    );
    assert_eq!(out["repositorySummary"], "nas, offsite");
}

#[test]
fn status_last_successful_snapshot_roundtrips() {
    let status: SnapshotPolicyStatus = from_yaml("lastSuccessfulSnapshot: 2026-06-09T02:00:00Z\n");
    assert_eq!(
        status.last_successful_snapshot.as_deref(),
        Some("2026-06-09T02:00:00Z")
    );
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["lastSuccessfulSnapshot"], "2026-06-09T02:00:00Z");
}

#[test]
fn adoption_summary_status_roundtrips() {
    let status: SnapshotPolicyStatus = from_yaml(
        "adoption:\n  \
             lastAdoptionAt: 2026-06-09T02:00:00Z\n  \
             lastAdoptedCount: 3\n  \
             totalAdopted: 42\n  \
             lastScanMatched: 3\n  \
             lastScanUnmatched: 7\n  \
             scanRequestedAt: 2026-06-10T00:00:00Z\n  \
             scanRequestedIdentity: postgres@billing\n",
    );
    let a = status.adoption.as_ref().expect("adoption");
    assert_eq!(a.last_adoption_at.as_deref(), Some("2026-06-09T02:00:00Z"));
    assert_eq!(a.last_adopted_count, Some(3));
    assert_eq!(a.total_adopted, Some(42));
    assert_eq!(a.last_scan_matched, Some(3));
    assert_eq!(a.last_scan_unmatched, Some(7));
    assert_eq!(a.scan_requested_at.as_deref(), Some("2026-06-10T00:00:00Z"));
    assert_eq!(
        a.scan_requested_identity.as_deref(),
        Some("postgres@billing")
    );

    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["adoption"]["lastAdoptedCount"], 3);
    assert_eq!(json["adoption"]["totalAdopted"], 42);
    assert_eq!(json["adoption"]["lastScanMatched"], 3);
    assert_eq!(json["adoption"]["lastScanUnmatched"], 7);
    let reparsed: SnapshotPolicyStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);

    // A pass that saw an EMPTY catalog stamps an explicit 0/0 — it must
    // survive the round-trip as `Some(0)`, distinct from "no pass yet".
    let empty_scan: SnapshotPolicyStatus =
        from_yaml("adoption:\n  lastScanMatched: 0\n  lastScanUnmatched: 0\n");
    let a = empty_scan.adoption.as_ref().expect("adoption");
    assert_eq!(
        (a.last_scan_matched, a.last_scan_unmatched),
        (Some(0), Some(0))
    );
    let wire = serde_json::to_value(&empty_scan).unwrap();
    assert_eq!(wire["adoption"]["lastScanMatched"], 0);
    assert_eq!(wire["adoption"]["lastScanUnmatched"], 0);

    // Absent ⇒ None, elided.
    let bare: SnapshotPolicyStatus = from_yaml("{}\n");
    assert!(bare.adoption.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("adoption")
            .is_none(),
        "absent adoption summary must be elided"
    );
}
