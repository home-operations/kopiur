use super::*;
use api::error::IdentityError;
use serde_json::{Value, json};

fn spec(v: Value) -> SnapshotPolicySpec {
    serde_json::from_value(v).expect("spec fixture decodes")
}

fn status(v: Value) -> SnapshotPolicyStatus {
    serde_json::from_value(v).expect("status fixture decodes")
}

/// Repositories a/b in the policy's namespace.
fn multi_spec_with_identity(hostname: Option<&str>) -> SnapshotPolicySpec {
    let mut s = json!({
        "repositories": [
            { "kind": "Repository", "name": "a" },
            { "kind": "Repository", "name": "b" },
        ],
        "sources": [ { "pvc": { "name": "data" } } ],
    });
    if let Some(h) = hostname {
        s["identity"] = json!({ "hostname": h });
    }
    spec(s)
}

/// A multi-repo status: per-repo pins for a/b (username `pg`, hostname =
/// the policy namespace `billing`), top-level identity None, with history.
fn multi_status_with_history() -> SnapshotPolicyStatus {
    status(json!({
        "resolved": { "repositories": [
            {
                "repository": { "kind": "Repository", "name": "a" },
                "identity": { "username": "pg", "hostname": "billing" },
            },
            {
                "repository": { "kind": "Repository", "name": "b" },
                "identity": { "username": "pg", "hostname": "billing" },
            },
        ] },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    }))
}

/// A `Client` whose every request returns a minimal `Repository` with no
/// `identityDefaults` — enough for the per-repo defaults GETs the guard
/// performs while resolving new identities.
fn mock_repo_client() -> Client {
    let body = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "r", "namespace": "billing" },
        "spec": {
            "backend": { "filesystem": { "path": "/r" } },
            "encryption": { "passwordSecretRef": { "name": "s" } },
        }
    });
    kopiur_testkit::json_client(body, "billing")
}

/// The audit's must-have: a multi-repo policy with history and an unacked
/// re-identifying edit is DENIED — the old code's early `?` on the (None)
/// top-level identity would have silently admitted this.
#[tokio::test]
async fn multi_repo_unacked_identity_change_with_history_is_denied() {
    let client = mock_repo_client();
    let outcome = check_identity_fork(
        Some(&client),
        "pg",
        "billing",
        &multi_spec_with_identity(Some("payments")), // pg@billing → pg@payments
        None,
        None,
        &multi_spec_with_identity(None),
        &multi_status_with_history(),
        None,
        None,
    )
    .await;
    match outcome.error {
        Some(ValidationError::Identity(IdentityError::IdentityWouldForkInRepository {
            repo,
            old,
            new,
        })) => {
            assert_eq!(repo, "Repository/billing/a", "first differing member named");
            assert_eq!(old, "pg@billing");
            assert_eq!(new, "pg@payments");
        }
        other => panic!("expected IdentityWouldForkInRepository, got {other:?}"),
    }
}

#[tokio::test]
async fn multi_repo_ack_annotation_releases_the_fork() {
    let client = mock_repo_client();
    let annotations: BTreeMap<String, String> = [(
        ALLOW_IDENTITY_CHANGE_ANNOTATION.to_string(),
        "intentional".to_string(),
    )]
    .into();
    let outcome = check_identity_fork(
        Some(&client),
        "pg",
        "billing",
        &multi_spec_with_identity(Some("payments")),
        None,
        Some(&annotations),
        &multi_spec_with_identity(None),
        &multi_status_with_history(),
        None,
        None,
    )
    .await;
    assert_eq!(outcome.error, None, "acked edit must be allowed");
}

#[tokio::test]
async fn multi_repo_no_history_allows_the_change() {
    let client = mock_repo_client();
    let no_history = status(json!({
        "resolved": { "repositories": [
            {
                "repository": { "kind": "Repository", "name": "a" },
                "identity": { "username": "pg", "hostname": "billing" },
            },
        ] }
    }));
    let outcome = check_identity_fork(
        Some(&client),
        "pg",
        "billing",
        &multi_spec_with_identity(Some("payments")),
        None,
        None,
        &multi_spec_with_identity(None),
        &no_history,
        None,
        None,
    )
    .await;
    assert_eq!(outcome, ForkOutcome::default());
}

/// An ADDED repository has no baseline → no fork. Single→multi: the old
/// top-level identity is keyed under the OLD single repo, matches the new
/// resolution for that member, and the new member is ignored.
#[tokio::test]
async fn added_repository_is_not_a_fork() {
    let client = mock_repo_client();
    let old_spec = spec(json!({
        "repository": { "kind": "Repository", "name": "a" },
        "sources": [ { "pvc": { "name": "data" } } ],
    }));
    let old_status = status(json!({
        "resolved": { "identity": { "username": "pg", "hostname": "billing" } },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    }));
    let outcome = check_identity_fork(
        Some(&client),
        "pg",
        "billing",
        &multi_spec_with_identity(None), // a + b, identity unchanged
        None,
        None,
        &old_spec,
        &old_status,
        None,
        None,
    )
    .await;
    assert_eq!(outcome.error, None, "added repo must not fork");
    assert!(
        outcome.warnings.is_empty(),
        "nothing was removed: {:?}",
        outcome.warnings
    );
}

/// …but the same single→multi edit that ALSO re-identifies the retained
/// member is still caught via the top-level-identity fallback baseline.
#[tokio::test]
async fn single_to_multi_edit_with_identity_change_is_denied() {
    let client = mock_repo_client();
    let old_spec = spec(json!({
        "repository": { "kind": "Repository", "name": "a" },
        "sources": [ { "pvc": { "name": "data" } } ],
    }));
    let old_status = status(json!({
        "resolved": { "identity": { "username": "pg", "hostname": "billing" } },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    }));
    let outcome = check_identity_fork(
        Some(&client),
        "pg",
        "billing",
        &multi_spec_with_identity(Some("payments")),
        None,
        None,
        &old_spec,
        &old_status,
        None,
        None,
    )
    .await;
    match outcome.error {
        Some(ValidationError::Identity(IdentityError::IdentityWouldForkInRepository {
            repo,
            ..
        })) => {
            assert_eq!(repo, "Repository/billing/a");
        }
        other => panic!("expected IdentityWouldForkInRepository, got {other:?}"),
    }
}

/// Removing a member from a multi-repo policy with history warns (never
/// denies), naming the removed repository. No client needed — the warning
/// is a pure spec diff.
#[tokio::test]
async fn removed_repository_with_history_warns() {
    let new_spec = spec(json!({
        "repositories": [ { "kind": "Repository", "name": "a" } ],
        "sources": [ { "pvc": { "name": "data" } } ],
    }));
    let outcome = check_identity_fork(
        None,
        "pg",
        "billing",
        &new_spec,
        None,
        None,
        &multi_spec_with_identity(None),
        &multi_status_with_history(),
        None,
        None,
    )
    .await;
    assert_eq!(outcome.error, None);
    assert_eq!(outcome.warnings.len(), 1, "{:?}", outcome.warnings);
    assert!(
        outcome.warnings[0].contains("Repository/billing/b"),
        "must name the removed repository: {:?}",
        outcome.warnings
    );
    assert!(
        !outcome.warnings[0].contains("Repository/billing/a,"),
        "must not name the retained repository: {:?}",
        outcome.warnings
    );
}

/// A single→single repository swap keeps its historical silence: no
/// removed-repo warning, and (identity unchanged) no fork.
#[tokio::test]
async fn single_repo_swap_stays_silent() {
    let client = mock_repo_client();
    let old_spec = spec(json!({
        "repository": { "kind": "Repository", "name": "a" },
        "sources": [ { "pvc": { "name": "data" } } ],
    }));
    let new_spec = spec(json!({
        "repository": { "kind": "Repository", "name": "b" },
        "sources": [ { "pvc": { "name": "data" } } ],
    }));
    let old_status = status(json!({
        "resolved": { "identity": { "username": "pg", "hostname": "billing" } },
        "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z",
    }));
    let outcome = check_identity_fork(
        Some(&client),
        "pg",
        "billing",
        &new_spec,
        None,
        None,
        &old_spec,
        &old_status,
        None,
        None,
    )
    .await;
    assert_eq!(outcome, ForkOutcome::default());
}

/// Multi→single edit: the retained member's baseline comes from the
/// per-repo entries (the top-level identity is None on a multi-repo
/// policy), so a re-identifying multi→single edit is still denied — with
/// the single-repo error, since the new shape is single.
#[tokio::test]
async fn multi_to_single_edit_with_identity_change_is_denied() {
    let client = mock_repo_client();
    let new_spec = spec(json!({
        "repository": { "kind": "Repository", "name": "a" },
        "identity": { "hostname": "payments" },
        "sources": [ { "pvc": { "name": "data" } } ],
    }));
    let outcome = check_identity_fork(
        Some(&client),
        "pg",
        "billing",
        &new_spec,
        None,
        None,
        &multi_spec_with_identity(None),
        &multi_status_with_history(),
        None,
        None,
    )
    .await;
    match outcome.error {
        Some(ValidationError::Identity(IdentityError::IdentityWouldFork { old, new })) => {
            assert_eq!(old, "pg@billing");
            assert_eq!(new, "pg@payments");
        }
        other => panic!("expected IdentityWouldFork, got {other:?}"),
    }
    // The dropped member b is surfaced as the removed-repo warning.
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("Repository/billing/b")),
        "{:?}",
        outcome.warnings
    );
}

/// No client on a multi-repo edit → degrade to allow (no new identities
/// resolvable), same fail-open posture as the single-repo arm.
#[tokio::test]
async fn multi_repo_without_client_degrades_to_allow() {
    let outcome = check_identity_fork(
        None,
        "pg",
        "billing",
        &multi_spec_with_identity(Some("payments")),
        None,
        None,
        &multi_spec_with_identity(None),
        &multi_status_with_history(),
        None,
        None,
    )
    .await;
    assert_eq!(outcome.error, None, "no client must degrade to allow");
}

/// The ONE acknowledgement rule both identity guards share: the annotation's
/// presence with any non-blank value acknowledges; blank or absent does not.
#[test]
fn acknowledged_is_presence_only() {
    let with = |v: &str| -> BTreeMap<String, String> {
        [
            ("unrelated".to_string(), "true".to_string()),
            (ALLOW_IDENTITY_CHANGE_ANNOTATION.to_string(), v.to_string()),
        ]
        .into()
    };
    for v in ["true", "yes", "false", "intentional"] {
        assert!(acknowledged(Some(&with(v))), "{v:?} acknowledges");
    }
    for v in ["", "  "] {
        assert!(!acknowledged(Some(&with(v))), "{v:?} does not acknowledge");
    }
    let absent: BTreeMap<String, String> = [("unrelated".to_string(), "true".to_string())].into();
    assert!(!acknowledged(Some(&absent)));
    assert!(!acknowledged(None));
}
