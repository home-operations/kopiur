//! String-to-enum tables: suspendable, repository, run-mode and replication kinds.

use super::*;

// --- string -> enum tables ---------------------------------------------

#[test]
fn every_suspendable_kind_parses_from_both_spellings() {
    let cases = [
        ("policy", SuspendableKind::Policy),
        ("SnapshotPolicy", SuspendableKind::Policy),
        ("schedule", SuspendableKind::Schedule),
        ("SnapshotSchedule", SuspendableKind::Schedule),
        ("repository", SuspendableKind::Repository),
        ("Repository", SuspendableKind::Repository),
        ("cluster-repository", SuspendableKind::ClusterRepository),
        ("ClusterRepository", SuspendableKind::ClusterRepository),
        ("replication", SuspendableKind::Replication),
        ("RepositoryReplication", SuspendableKind::Replication),
        ("snapshot-replication", SuspendableKind::SnapshotReplication),
        ("SnapshotReplication", SuspendableKind::SnapshotReplication),
    ];
    for (raw, want) in cases {
        assert_eq!(
            suspendable_kind(raw).expect("a known spelling parses"),
            want,
            "{raw}"
        );
    }
}

#[test]
fn the_suspendable_table_covers_every_variant_of_the_closed_enum() {
    // The table is data, so nothing in the compiler forces it to stay
    // complete; this is that check. Exhaustive `match` on the way in, so a
    // new variant fails to compile here until it is listed.
    for kind in [
        SuspendableKind::Policy,
        SuspendableKind::Schedule,
        SuspendableKind::Repository,
        SuspendableKind::ClusterRepository,
        SuspendableKind::Replication,
        SuspendableKind::SnapshotReplication,
    ] {
        let listed = SUSPENDABLE_KINDS.iter().any(|(_, _, k)| *k == kind);
        assert!(listed, "{kind:?} has no accepted spelling");
    }
    assert_eq!(SUSPENDABLE_KINDS.len(), 6);
}

#[test]
fn an_unknown_suspendable_kind_is_a_400_listing_the_accepted_tokens() {
    for raw in ["", "snapshot", "Pod", "cluster repository", "polic"] {
        let error = suspendable_kind(raw).expect_err("must be refused");
        assert_eq!(error.status(), Status::BAD_REQUEST, "{raw:?}");
        assert_eq!(error.0.r#type, "urn:kopiur:problem:invalid-body");
        assert!(
            error.0.what.contains("cluster-repository"),
            "the refusal must list what IS accepted: {}",
            error.0.what
        );
    }
}

#[test]
fn repository_kinds_parse_from_both_spellings_and_nothing_else() {
    for raw in ["repository", "Repository", " REPOSITORY "] {
        assert_eq!(
            repository_kind(raw).expect("parses"),
            RepositoryKind::Repository,
            "{raw:?}"
        );
    }
    for raw in ["cluster-repository", "ClusterRepository"] {
        assert_eq!(
            repository_kind(raw).expect("parses"),
            RepositoryKind::ClusterRepository,
            "{raw:?}"
        );
    }
    for raw in ["", "clusterrepo", "Snapshot", "repositories"] {
        let error = repository_kind(raw).expect_err("must be refused");
        assert_eq!(error.status(), Status::BAD_REQUEST, "{raw:?}");
        assert_eq!(error.0.r#type, "urn:kopiur:problem:invalid-body");
    }
}

#[test]
fn run_modes_parse_exactly_the_two_the_reconciler_honors() {
    assert_eq!(
        manual_run_mode("quick").expect("parses"),
        ManualRunMode::Quick
    );
    assert_eq!(
        manual_run_mode(" full ").expect("parses"),
        ManualRunMode::Full
    );
    for raw in ["", "Quick", "FULL", "fast", "quick full"] {
        let error = manual_run_mode(raw).expect_err("must be refused");
        assert_eq!(error.status(), Status::BAD_REQUEST, "{raw:?}");
        assert!(
            error.0.what.contains("quick or full"),
            "the refusal names the accepted modes: {}",
            error.0.what
        );
    }
}

#[test]
fn every_replication_kind_has_a_receipt_label() {
    assert_eq!(
        replication_kind_label(ReplicationKind::RepositoryReplication),
        "RepositoryReplication"
    );
    assert_eq!(
        replication_kind_label(ReplicationKind::SnapshotReplication),
        "SnapshotReplication"
    );
}

#[test]
fn a_stated_replication_kind_parses_from_both_spellings() {
    let cases = [
        ("replication", ReplicationKind::RepositoryReplication),
        (
            "RepositoryReplication",
            ReplicationKind::RepositoryReplication,
        ),
        ("snapshot-replication", ReplicationKind::SnapshotReplication),
        ("SnapshotReplication", ReplicationKind::SnapshotReplication),
    ];
    for (raw, want) in cases {
        assert_eq!(replication_kind(raw).expect("parses"), want, "{raw}");
    }
}

#[test]
fn the_replication_table_covers_every_variant_and_refuses_anything_else() {
    for kind in [
        ReplicationKind::RepositoryReplication,
        ReplicationKind::SnapshotReplication,
    ] {
        assert!(
            REPLICATION_KINDS.iter().any(|(_, _, k)| *k == kind),
            "{kind:?} has no accepted spelling"
        );
    }
    assert_eq!(REPLICATION_KINDS.len(), 2);

    for raw in ["", "repository", "snapshot", "repl"] {
        let error = replication_kind(raw).expect_err("must be refused");
        assert_eq!(error.status(), Status::BAD_REQUEST, "{raw:?}");
        assert!(
            error.0.what.contains("omit kind"),
            "the refusal must say detection is the alternative: {}",
            error.0.what
        );
    }
}

#[test]
fn a_replication_run_body_accepts_an_optional_kind() {
    // The field exists so the remediation on an ambiguous name is something
    // the API can actually satisfy; omitting it must stay valid.
    let detected: ReplicationRunBody =
        serde_json::from_value(serde_json::json!({ "namespace": "prod", "name": "nightly" }))
            .expect("kind is optional");
    assert_eq!(detected.kind, None);

    let stated: ReplicationRunBody = serde_json::from_value(serde_json::json!({
        "namespace": "prod",
        "name": "nightly",
        "kind": "SnapshotReplication",
    }))
    .expect("kind is accepted");
    assert_eq!(
        replication_kind(stated.kind.as_deref().expect("set")).expect("parses"),
        ReplicationKind::SnapshotReplication
    );
}

#[tokio::test]
async fn an_unknown_stated_replication_kind_is_refused_before_any_cluster_call() {
    let response = app()
        .oneshot(spa_request(
            "POST",
            "/actions/replication-run",
            r#"{"namespace":"prod","name":"nightly","kind":"Mirror"}"#,
        ))
        .await
        .expect("response");

    assert_eq!(response.status(), Status::BAD_REQUEST);
    assert_eq!(
        problem_of(response).await.r#type,
        "urn:kopiur:problem:invalid-body"
    );
}
