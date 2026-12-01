use super::*;

#[test]
fn no_annotation_is_no_request() {
    for kind in [ReplicationKind::Repository, ReplicationKind::Snapshot] {
        assert_eq!(
            manual_run_request(kind, None, None, "ns", "r").expect("ok"),
            None
        );
        assert_eq!(
            manual_run_request(kind, Some(&BTreeMap::new()), None, "ns", "r").expect("ok"),
            None
        );
    }
}

#[test]
fn a_fresh_request_is_returned_verbatim_and_parsed() {
    let a = requested(RAW);
    let req = manual_run_request(ReplicationKind::Repository, Some(&a), None, "ns", "r")
        .expect("ok")
        .expect("requested");
    assert_eq!(req.raw, RAW, "status pins the value the user wrote");
    assert_eq!(req.at.to_rfc3339(), "2026-06-11T12:00:00+00:00");
}

#[test]
fn dedupe_answers_only_terminal_phases_of_the_same_timestamp() {
    let a = requested(RAW);
    let ask = |st: Option<&ReplicationManualRunStatus>| {
        manual_run_request(ReplicationKind::Snapshot, Some(&a), st, "ns", "r").expect("ok")
    };
    // Terminal, same timestamp: answered, so the request is not re-driven.
    for terminal in [
        ReplicationManualRunPhase::Succeeded,
        ReplicationManualRunPhase::Failed,
    ] {
        assert!(
            ask(Some(&status(RAW, terminal.clone()))).is_none(),
            "{terminal:?} answers the request"
        );
    }
    // Not terminal: still owed. `Pending` is the suspended case — the whole
    // reason a request survives a suspend instead of being dropped.
    for open in [
        ReplicationManualRunPhase::Pending,
        ReplicationManualRunPhase::Running,
        ReplicationManualRunPhase::Unknown("Queued".into()),
    ] {
        assert!(
            ask(Some(&status(RAW, open.clone()))).is_some(),
            "{open:?} does not answer the request"
        );
    }
    // A terminal answer to a DIFFERENT timestamp answers nothing: a new
    // annotation value is a new run.
    assert!(
        ask(Some(&status(
            "2026-06-11T13:00:00Z",
            ReplicationManualRunPhase::Succeeded
        )))
        .is_some()
    );
}

#[test]
fn an_answered_request_stays_answered_even_if_the_value_is_later_garbage() {
    // Dedupe runs BEFORE parsing on purpose: re-writing the annotation to
    // garbage must not resurrect a finished run (it would also be refused
    // at admission, but the controller cannot rely on that).
    let a = requested("yesterday");
    let answered = status("yesterday", ReplicationManualRunPhase::Succeeded);
    assert!(
        manual_run_request(
            ReplicationKind::Repository,
            Some(&a),
            Some(&answered),
            "ns",
            "r"
        )
        .expect("ok")
        .is_none()
    );
}

#[test]
fn garbage_is_a_validation_error_naming_this_kinds_run_command() {
    let a = requested("yesterday");
    for (kind, want) in [
        (ReplicationKind::Repository, "--kind repository"),
        (ReplicationKind::Snapshot, "--kind snapshot"),
    ] {
        let err = manual_run_request(kind, Some(&a), None, "ns", "r").expect_err("garbage");
        let msg = err.to_string();
        assert!(msg.contains("must be an RFC3339 timestamp"), "{msg}");
        assert!(msg.contains("kubectl kopiur replication run"), "{msg}");
        assert!(msg.contains(want), "{msg}");
    }
}

#[test]
fn manual_job_names_are_deterministic_bounded_and_collision_free() {
    let at = DateTime::parse_from_rfc3339("2026-06-11T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let repo = manual_replication_job_name(ReplicationKind::Repository, "offsite", at);
    let snap = manual_replication_job_name(ReplicationKind::Snapshot, "offsite", at);
    assert_eq!(
        repo,
        manual_replication_job_name(ReplicationKind::Repository, "offsite", at),
        "deterministic: the same request re-observes its own Job"
    );
    // Distinct from each other AND from the cron per-slot names of both
    // kinds at the same second (`-repl-`/`-srepl-`).
    assert_ne!(repo, snap);
    for n in [&repo, &snap] {
        assert!(n.len() <= 52, "{n}");
        assert_ne!(n.as_str(), &format!("offsite-repl-{}", at.timestamp()));
        assert_ne!(n.as_str(), &format!("offsite-srepl-{}", at.timestamp()));
    }
    let long = "a-very-long-repository-replication-name-blowing-the-dns-budget";
    for kind in [ReplicationKind::Repository, ReplicationKind::Snapshot] {
        assert!(manual_replication_job_name(kind, long, at).len() <= 52);
    }
}
