use super::*;

fn repo_with(phase: &str, conditions: Vec<serde_json::Value>) -> RepoSummary {
    let repo: Repository = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "media" },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "creds", "key": "KOPIA_PASSWORD" } }
        },
        "status": { "phase": phase, "conditions": conditions },
    }))
    .expect("repository fixture");
    summarize_repository(&repo)
}

// --- snapshot policies (#368 M10: the RepositoriesReady gate) ------------

fn policy_with(conditions: Vec<serde_json::Value>) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "media" },
        "spec": {
            "repositories": [
                { "kind": "Repository", "name": "nas" },
                { "kind": "Repository", "name": "offsite" },
            ],
            "sources": [ { "pvc": { "name": "data" } } ],
        },
        "status": { "conditions": conditions },
    }))
    .expect("policy fixture")
}

#[test]
fn a_repo_gated_policy_warns_and_names_the_not_ready_repos() {
    // The recipe-level park (#368): part of a multi-repo fleet is down, the
    // ready subset keeps processing, and nothing phase-shaped says so. The
    // registry row is Warn-severity (a deliberately-parked repository is a
    // plausible configuration), so doctor surfaces it without going red.
    let w = Work {
        policies: vec![policy_with(vec![condition(
            kopiur_api::consts::REPOSITORIES_READY_CONDITION,
            "False",
            kopiur_api::consts::REPOSITORY_NOT_READY_REASON,
            "repository(ies) not Ready: Repository/media/offsite — backups, retention, \
                 adoption and verification against them are deferred until they recover",
        )])],
        ..Work::default()
    };
    let outcome = check_stuck(&w, std::time::Duration::from_secs(3600), now());
    let Outcome::Warn(msg) = outcome else {
        panic!("expected Warn, got {outcome:?}");
    };
    assert!(msg.contains("snapshotpolicy media/pg"), "{msg}");
    assert!(msg.contains("RepositoriesReady=False"), "{msg}");
    assert!(msg.contains("Repository/media/offsite"), "{msg}");
}

#[test]
fn a_healthy_or_cleared_policy_is_not_reported() {
    // No conditions at all (a never-gated policy)…
    assert_eq!(policy_stuck(&policy_with(vec![])), None);
    // …and a cleared gate (True) both stay silent.
    assert_eq!(
        policy_stuck(&policy_with(vec![condition(
            kopiur_api::consts::REPOSITORIES_READY_CONDITION,
            "True",
            "AllRepositoriesReady",
            "every referenced repository is Ready",
        )])),
        None
    );
}

// --- repositories --------------------------------------------------------

#[test]
fn a_held_mass_deletion_breaker_fails_the_repository_check() {
    // Phase-green but blocked: the repository is Ready while a whole
    // deletion wave is frozen awaiting acknowledgement.
    let repo = repo_with(
        "Ready",
        vec![condition(
            kopiur_api::consts::MASS_DELETION_HELD_CONDITION,
            "True",
            kopiur_api::consts::MASS_DELETION_THRESHOLD_EXCEEDED_REASON,
            "12 pending deletions are at/above the threshold of 10; run: kubectl annotate …",
        )],
    );
    let (what, ..) = fail_parts(&check_repos_ready(&[repo]));
    assert!(what.contains("Repository/media/nas"), "{what}");
    assert!(what.contains("MassDeletionHeld=True"), "{what}");
    assert!(what.contains("kubectl annotate"), "{what}");
}

#[test]
fn a_ready_repository_with_no_gates_passes() {
    assert!(matches!(
        check_repos_ready(&[repo_with(
            "Ready",
            vec![condition("Ready", "True", "Connected", "connected")]
        )]),
        Outcome::Pass
    ));
}

/// X-15: an unregistered reason takes the tripping row's severity. The
/// mass-deletion breaker row (`MassDeletionHeld=True`) is a Fail row, so an
/// unknown reason on it fails — with the raw reason and the upgrade hint.
#[test]
fn an_unregistered_repository_gate_reason_on_a_fail_row_fails() {
    assert_eq!(
        kopiur_api::gates::MASS_DELETION_HELD_GATE.severity,
        GateSeverity::Fail
    );
    let repo = repo_with(
        "Ready",
        vec![condition(
            kopiur_api::consts::MASS_DELETION_HELD_CONDITION,
            "True",
            "SomeFutureHold",
            "held for a reason from the future",
        )],
    );
    let (what, ..) = fail_parts(&check_repos_ready(&[repo]));
    assert!(what.contains("SomeFutureHold"), "{what}");
    assert!(what.contains(UPGRADE_PLUGIN_FIX), "{what}");
}

/// …and an unknown reason on a Warn row (`Seeded=False`) still only warns.
#[test]
fn an_unregistered_repository_gate_reason_warns() {
    let repo = repo_with(
        "Ready",
        vec![condition(
            kopiur_api::consts::SEEDED_CONDITION,
            "False",
            "SomeFutureSeedState",
            "seeding for a reason from the future",
        )],
    );
    let Outcome::Warn(msg) = check_repos_ready(&[repo]) else {
        panic!("an unregistered reason on a Warn row must warn");
    };
    assert!(msg.contains("SomeFutureSeedState"), "{msg}");
    // Naming the skew without naming the remedy is half a report: this Warn
    // carries no `fix:` line of its own, so the upgrade hint has to be in it.
    assert!(msg.contains(UPGRADE_PLUGIN_FIX), "{msg}");
}

#[test]
fn an_unready_repository_still_fails_with_its_ready_message() {
    let repo = repo_with(
        "Degraded",
        vec![condition(
            "Ready",
            "False",
            "ConnectFailed",
            "credentials rejected",
        )],
    );
    let (what, ..) = fail_parts(&check_repos_ready(&[repo]));
    assert!(what.contains("Repository/media/nas (Degraded"), "{what}");
    assert!(what.contains("credentials rejected"), "{what}");
}

#[test]
fn a_failing_repository_still_lists_its_warn_level_findings() {
    let unready = repo_with(
        "Degraded",
        vec![condition(
            "Ready",
            "False",
            "ConnectFailed",
            "credentials rejected",
        )],
    );
    let mut skewed = repo_with(
        "Ready",
        vec![condition(
            kopiur_api::consts::MASS_DELETION_HELD_CONDITION,
            "True",
            "SomeFutureHold",
            "held for a reason from the future",
        )],
    );
    skewed.name = "archive".into();
    let (what, ..) = fail_parts(&check_repos_ready(&[unready, skewed]));
    assert!(what.contains("credentials rejected"), "{what}");
    assert!(
        what.contains("SomeFutureHold"),
        "a Fail must not swallow the warn-level lines: {what}"
    );
}

#[test]
fn a_kopia_server_repository_without_maintenance_is_healthy() {
    let repo: Repository = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "media" },
        "spec": { "backend": { "kopiaServer": {
            "url": "https://kopia:51515",
            "login": { "username": "u", "hostname": "h", "passwordSecretRef": { "name": "p" } },
        } } },
        "status": { "phase": "Ready", "conditions": [condition(
            kopiur_api::consts::MAINTENANCE_CONFIGURED_CONDITION,
            "False",
            kopiur_api::consts::MAINTENANCE_MANAGED_BY_SERVER_REASON,
            "the server's owner runs maintenance",
        )] },
    }))
    .expect("repository fixture");
    let outcome = check_repos_ready(&[summarize_repository(&repo)]);
    assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");
}
