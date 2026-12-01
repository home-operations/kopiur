//! Regression for the inert "derived from source" contract (found by the
//! kubectl-plugin e2e): a snapshotRef Restore with no spec.repository was
//! refused with "restore requires spec.repository" even though the CRD
//! documents derivation. The pure derivation must cover both snapshot
//! origins. (Moved here from the controller when the browse data-plane
//! started sharing it.)
use super::super::repository_ref_for;
use crate::Snapshot;
use crate::common::RepositoryKind;

fn snap(v: serde_json::Value) -> Snapshot {
    serde_json::from_value(v).expect("snapshot fixture")
}

#[test]
fn produced_snapshot_uses_the_pinned_resolved_repository() {
    let s = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "media" },
        "spec": { "policyRef": { "name": "pol" } },
        "status": { "resolved": { "repository": { "kind": "ClusterRepository", "name": "nas" } } }
    }));
    let rref = repository_ref_for(&s).expect("derived");
    assert_eq!(rref.kind, RepositoryKind::ClusterRepository);
    assert_eq!(rref.name, "nas");
}

#[test]
fn discovered_snapshot_uses_the_owning_repository() {
    for (kind_str, kind) in [
        ("Repository", RepositoryKind::Repository),
        ("ClusterRepository", RepositoryKind::ClusterRepository),
    ] {
        let s = snap(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": {
                "name": "repo-disc-abc", "namespace": "media",
                "ownerReferences": [{
                    "apiVersion": "kopiur.home-operations.com/v1alpha1",
                    "kind": kind_str, "name": "nas", "uid": "u1", "controller": true
                }]
            },
            "spec": {},
            "status": { "phase": "Discovered", "origin": "discovered" }
        }));
        let rref = repository_ref_for(&s).expect(kind_str);
        assert_eq!(rref.kind, kind, "{kind_str}");
        assert_eq!(rref.name, "nas");
        assert_eq!(rref.namespace, None, "resolved relative to the snapshot ns");
    }
}

#[test]
fn spec_pin_wins_over_owner_ref_but_loses_to_status() {
    // Precedence: status.resolved.repository → spec.repository → ownerRef.
    // A replication copy CR (or multi-repo fan-out child) carries the
    // spec pin from CREATE, before any status exists…
    let spec_only = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": {
            "name": "s", "namespace": "media",
            // A repository ownerRef that must NOT win over the spec pin.
            "ownerReferences": [{
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Repository", "name": "owner-repo", "uid": "u1"
            }]
        },
        "spec": { "repository": { "kind": "ClusterRepository", "name": "offsite" } }
    }));
    let rref = repository_ref_for(&spec_only).expect("derived from spec");
    assert_eq!(rref.kind, RepositoryKind::ClusterRepository);
    assert_eq!(rref.name, "offsite");

    // …and once the run-time status pin lands, it stays authoritative.
    let with_status = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "media" },
        "spec": { "repository": { "kind": "ClusterRepository", "name": "offsite" } },
        "status": { "resolved": { "repository": { "kind": "Repository", "name": "nas" } } }
    }));
    let rref = repository_ref_for(&with_status).expect("derived from status");
    assert_eq!(rref.kind, RepositoryKind::Repository);
    assert_eq!(rref.name, "nas");
}

#[test]
fn foreign_owners_and_bare_snapshots_derive_nothing() {
    // A non-kopiur owner (e.g. a Job) must not be mistaken for a repository.
    let s = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": {
            "name": "s", "namespace": "media",
            "ownerReferences": [{
                "apiVersion": "batch/v1", "kind": "Job", "name": "j", "uid": "u2"
            }]
        },
        "spec": {}
    }));
    assert!(repository_ref_for(&s).is_none());
}
