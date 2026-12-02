//! The 5-way contract of [`effective_repository_ref`] — the single
//! launch/deletion/pin/preflight repository decision (multi-repo fan-out,
//! #368). Specs are constructed directly, the same shapes admission
//! accepts now that the M7 feature gate is lifted.
use super::super::effective_repository_ref;
use crate::error::{SnapshotError, ValidationError};
use crate::{Snapshot, SnapshotPolicySpec};

fn snap(v: serde_json::Value) -> Snapshot {
    serde_json::from_value(v).expect("snapshot fixture")
}

fn policy(v: serde_json::Value) -> SnapshotPolicySpec {
    serde_json::from_value(v).expect("policy fixture")
}

fn multi_policy() -> SnapshotPolicySpec {
    policy(serde_json::json!({
        "repositories": [
            { "kind": "Repository", "name": "a" },
            { "kind": "ClusterRepository", "name": "b" },
        ],
        "sources": [ { "pvc": { "name": "d" } } ],
    }))
}

#[test]
fn no_policy_ref_short_circuits_to_the_rows_own_derivation() {
    // A replication copy CR: no policyRef, spec pin present. The policy
    // argument (a multi-repo recipe that does NOT list the pin) is
    // ignored — it is not this row's recipe.
    let s = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "copy", "namespace": "media" },
        "spec": { "repository": { "kind": "ClusterRepository", "name": "offsite" } }
    }));
    let r = effective_repository_ref(&s, &multi_policy(), "media").unwrap();
    assert_eq!(r.name, "offsite");

    // …and a bare row with nothing to derive from is a NAMED error,
    // never a guess.
    let bare = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "bare", "namespace": "media" },
        "spec": {}
    }));
    assert!(matches!(
        effective_repository_ref(&bare, &multi_policy(), "media").unwrap_err(),
        ValidationError::Snapshot(SnapshotError::SnapshotRepositoryUnresolvable { snapshot }) if snapshot == "bare"
    ));
}

#[test]
fn pin_that_is_a_member_wins() {
    let s = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "media" },
        "spec": {
            "policyRef": { "name": "pol" },
            // Normalized pin: the Repository member resolves to
            // media/a, and so does this explicit-namespace pin.
            "repository": { "kind": "Repository", "name": "a", "namespace": "media" }
        }
    }));
    let r = effective_repository_ref(&s, &multi_policy(), "media").unwrap();
    assert_eq!(r.name, "a");
    assert_eq!(r.namespace.as_deref(), Some("media"));
}

#[test]
fn pin_edited_out_of_the_policy_is_terminal() {
    let s = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "media" },
        "spec": {
            "policyRef": { "name": "pol" },
            "repository": { "kind": "Repository", "name": "gone", "namespace": "media" }
        }
    }));
    let err = effective_repository_ref(&s, &multi_policy(), "media").unwrap_err();
    match err {
        ValidationError::Snapshot(SnapshotError::SnapshotPinNotInPolicy { pin, policy, valid }) => {
            assert_eq!(pin, "Repository/media/gone");
            assert_eq!(policy, "pol");
            assert_eq!(valid, "Repository/media/a, ClusterRepository/b");
        }
        other => panic!("expected SnapshotPinNotInPolicy, got {other:?}"),
    }
}

#[test]
fn unpinned_single_repo_child_uses_the_single_ref() {
    let single = policy(serde_json::json!({
        "repository": { "kind": "Repository", "name": "r" },
        "sources": [ { "pvc": { "name": "d" } } ],
    }));
    let s = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "media" },
        "spec": { "policyRef": { "name": "pol" } }
    }));
    // Verbatim — byte-identical to the pre-multi-repo behavior (no
    // namespace materialized that the spec didn't carry).
    let r = effective_repository_ref(&s, &single, "media").unwrap();
    assert_eq!(r.name, "r");
    assert_eq!(r.namespace, None);
}

#[test]
fn unpinned_multi_repo_child_is_refused_never_guessed() {
    let s = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "media" },
        "spec": { "policyRef": { "name": "pol" } }
    }));
    assert!(matches!(
        effective_repository_ref(&s, &multi_policy(), "media").unwrap_err(),
        ValidationError::Snapshot(SnapshotError::MultiRepoSnapshotUnpinned { policy }) if policy == "pol"
    ));
}

#[test]
fn pin_against_a_single_repo_policy_still_checks_membership() {
    // A multi→single edit that removed the pinned repo is the same
    // "edited out from under the pin" terminal error, not a silent
    // re-target onto the surviving repository.
    let single = policy(serde_json::json!({
        "repository": { "kind": "Repository", "name": "kept" },
        "sources": [ { "pvc": { "name": "d" } } ],
    }));
    let s = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "media" },
        "spec": {
            "policyRef": { "name": "pol" },
            "repository": { "kind": "Repository", "name": "removed", "namespace": "media" }
        }
    }));
    assert!(matches!(
        effective_repository_ref(&s, &single, "media").unwrap_err(),
        ValidationError::Snapshot(SnapshotError::SnapshotPinNotInPolicy { .. })
    ));
    // …while a pin that matches the single ref proceeds.
    let matching = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "media" },
        "spec": {
            "policyRef": { "name": "pol" },
            "repository": { "kind": "Repository", "name": "kept", "namespace": "media" }
        }
    }));
    assert_eq!(
        effective_repository_ref(&matching, &single, "media")
            .unwrap()
            .name,
        "kept"
    );
}
