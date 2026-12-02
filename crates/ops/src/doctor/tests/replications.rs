use super::*;

fn healthy_repl_repos() -> Vec<RepoSummary> {
    vec![
        named_repo("src", "media", "Ready", ""),
        named_repo("dst", "media", "Ready", ""),
    ]
}

#[test]
fn healthy_snapshot_replication_passes() {
    let items = [replication(
        serde_json::json!({}),
        serde_json::json!({ "phase": "Succeeded" }),
    )];
    let outcome = evaluate_snapshot_replications(&items, Some(&healthy_repl_repos()), false);
    assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
}

#[test]
fn unresolvable_destination_ref_fails_naming_the_ref() {
    let repos = vec![named_repo("src", "media", "Ready", "")];
    let items = [replication(serde_json::json!({}), serde_json::json!({}))];
    let (what, why, _) = fail_parts(&evaluate_snapshot_replications(&items, Some(&repos), false));
    assert!(
        what.contains("media/to-offsite: destinationRef Repository dst does not resolve"),
        "{what}"
    );
    assert!(why.contains("cannot copy"), "{why}");
}

#[test]
fn unready_source_repo_fails_with_the_ready_message() {
    let repos = vec![
        named_repo(
            "src",
            "media",
            "Failed",
            "credentials rejected; fix the Secret",
        ),
        named_repo("dst", "media", "Ready", ""),
    ];
    let items = [replication(serde_json::json!({}), serde_json::json!({}))];
    let (what, _, _) = fail_parts(&evaluate_snapshot_replications(&items, Some(&repos), false));
    assert!(
        what.contains("sourceRef Repository src is not Ready (Failed: credentials rejected"),
        "{what}"
    );
}

#[test]
fn suspended_replication_warns() {
    let items = [replication(
        serde_json::json!({ "suspend": true }),
        serde_json::json!({}),
    )];
    let outcome = evaluate_snapshot_replications(&items, Some(&healthy_repl_repos()), false);
    let Outcome::Warn(msg) = outcome else {
        panic!("suspend must warn, got {outcome:?}");
    };
    assert!(msg.contains("media/to-offsite is suspended"), "{msg}");
}

#[test]
fn failed_replication_surfaces_the_condition_message() {
    let items = [replication(
        serde_json::json!({}),
        serde_json::json!({
            "phase": "Failed",
            "conditions": [condition(
                "Ready",
                "False",
                "ReplicationFailed",
                "kopia snapshot migrate exited 1: destination repository not initialized",
            )],
        }),
    )];
    let (what, _, fix) = fail_parts(&evaluate_snapshot_replications(
        &items,
        Some(&healthy_repl_repos()),
        false,
    ));
    assert!(
        what.contains("media/to-offsite last run Failed: kopia snapshot migrate exited 1"),
        "{what}"
    );
    assert!(
        fix.contains("kubectl describe snapshotreplication"),
        "{fix}"
    );
}

#[test]
fn overlap_condition_is_surfaced_as_a_warning() {
    let items = [replication(
        serde_json::json!({}),
        serde_json::json!({
            "phase": "Succeeded",
            "conditions": [condition(
                "IdentityOverlap",
                "True",
                "DestinationPolicyOverlap",
                "selection overlaps pg@billing:/pvc/data written by SnapshotPolicy media/pg",
            )],
        }),
    )];
    let outcome = evaluate_snapshot_replications(&items, Some(&healthy_repl_repos()), false);
    let Outcome::Warn(msg) = outcome else {
        panic!("an overlap condition must warn, got {outcome:?}");
    };
    assert!(msg.contains("IdentityOverlap"), "{msg}");
    assert!(msg.contains("pg@billing:/pvc/data"), "{msg}");
}

#[test]
fn missing_repo_listing_skips_ref_checks_but_keeps_the_rest() {
    // Repos unlistable (not permitted): the resolve arm is skipped — no false Fail —
    // while a suspended replication still warns.
    let items = [replication(
        serde_json::json!({ "suspend": true }),
        serde_json::json!({}),
    )];
    let outcome = evaluate_snapshot_replications(&items, None, false);
    assert!(matches!(outcome, Outcome::Warn(_)), "{outcome:?}");
}

#[test]
fn cross_namespace_ref_is_not_reported_missing_under_a_namespaced_scope() {
    // Under `-n media`, a sourceRef pinned to another namespace is simply
    // not listable — "not found" proves nothing there and must not Fail.
    let items = [replication(
        serde_json::json!({
            "sourceRef": { "kind": "Repository", "name": "src", "namespace": "backups" },
        }),
        serde_json::json!({}),
    )];
    let repos = vec![named_repo("dst", "media", "Ready", "")];
    let outcome = evaluate_snapshot_replications(&items, Some(&repos), false);
    assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
    // Under -A the same miss IS conclusive.
    let outcome = evaluate_snapshot_replications(&items, Some(&repos), true);
    assert!(matches!(outcome, Outcome::Fail { .. }), "{outcome:?}");
}
