use super::*;

// --- one finding per object ----------------------------------------------

#[test]
fn a_blocked_snapshot_is_one_failing_finding_with_the_gate_fix() {
    let w = work(
        vec![snap_at("Pending", 1, vec![mover_blocked_condition()])],
        vec![],
    );
    let (_, objects) = stuck(&w, std::time::Duration::from_secs(3600), now());
    assert_eq!(objects.len(), 1, "{objects:?}");
    let finding = &objects[0];
    assert_eq!(finding.kind, FindingKind::Snapshot);
    assert_eq!(finding.namespace.as_deref(), Some("media"));
    assert_eq!(finding.name, "nightly-1");
    assert_eq!(finding.severity, FindingSeverity::Fail);
    assert!(
        finding.message.contains("PrivilegedMoverNotPermitted"),
        "{}",
        finding.message
    );
    assert!(
        !finding.message.contains("snapshot media/nightly-1"),
        "the object is named by its fields, not repeated in the message: {}",
        finding.message
    );
    assert!(
        finding
            .fix
            .as_deref()
            .is_some_and(|f| f.contains("operator's own diagnosis")),
        "{:?}",
        finding.fix
    );
}

#[test]
fn failures_are_dated_and_only_recent_unexplained_ones_fail() {
    let at = (now() - chrono::Duration::minutes(5)).to_rfc3339();
    let readonly = snapshot(
        serde_json::json!({ "name": "ro-1", "namespace": "media", "creationTimestamp": ago(10) }),
        serde_json::json!({
            "phase": "Failed",
            "conditions": [
                { "type": kopiur_api::consts::REPOSITORY_WRITABLE_CONDITION,
                  "status": "False",
                  "reason": kopiur_api::consts::REPOSITORY_READ_ONLY_REASON,
                  "message": "repository nas is ReadOnly", "lastTransitionTime": at },
            ],
        }),
    );
    let w = work(
        vec![
            failed_snapshot("nightly-1", 30),
            failed_snapshot("nightly-0", 60 * 24 * 7),
            readonly,
        ],
        vec![],
    );
    let (_, objects) = recent_failures(&w, std::time::Duration::from_secs(24 * 3600), now());
    let severity = |name: &str| {
        objects
            .iter()
            .find(|o| o.name == name)
            .map(|o| o.severity)
            .unwrap_or_else(|| panic!("{name} missing from {objects:?}"))
    };
    assert_eq!(severity("nightly-1"), FindingSeverity::Fail);
    assert_eq!(severity("nightly-0"), FindingSeverity::Warn, "history");
    assert_eq!(severity("ro-1"), FindingSeverity::Warn, "explained");
    let recent = objects.iter().find(|o| o.name == "nightly-1").unwrap();
    assert_eq!(
        recent.message,
        "the mover Job failed: kopia could not connect"
    );
    assert_eq!(
        recent.at,
        Some(now() - chrono::Duration::minutes(30)),
        "a failure carries when it happened"
    );
}

#[test]
fn an_unready_repository_is_a_finding_on_that_repository() {
    let (_, objects) = repos_ready(&[named_repo("nas", "media", "Failed", "bucket gone")]);
    assert_eq!(
        objects,
        vec![ObjectFinding {
            kind: FindingKind::Repository,
            namespace: Some("media".into()),
            name: "nas".into(),
            severity: FindingSeverity::Fail,
            message: "not Ready (Failed: bucket gone)".into(),
            fix: None,
            at: None,
        }]
    );
}

#[test]
fn a_replication_names_itself_once_per_problem() {
    let items = [replication(
        serde_json::json!({ "suspend": true }),
        serde_json::json!({ "phase": "Succeeded" }),
    )];
    let repos = vec![named_repo("src", "media", "Ready", "")];
    let (_, objects) = snapshot_replications(&items, Some(&repos), false);
    let summary: Vec<(FindingKind, &str, FindingSeverity, &str)> = objects
        .iter()
        .map(|o| (o.kind, o.name.as_str(), o.severity, o.message.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                FindingKind::SnapshotReplication,
                "to-offsite",
                FindingSeverity::Fail,
                "destinationRef Repository dst does not resolve to any listed repository"
            ),
            (
                FindingKind::SnapshotReplication,
                "to-offsite",
                FindingSeverity::Warn,
                "is suspended (spec.suspend: true); no replication runs until resumed"
            ),
        ]
    );
}

/// X-15: `first_gate` ranks registered Fail > unregistered Fail-row >
/// registered Warn > unregistered Warn-row, whatever order the conditions
/// arrive in.
#[test]
fn first_gate_ranks_by_severity_then_registration() {
    use kopiur_api::consts::{
        MASS_DELETION_HELD_CONDITION, MASS_DELETION_THRESHOLD_EXCEEDED_REASON, SEEDED_CONDITION,
        WAITING_FOR_SEED_SOURCE_REASON,
    };
    let cond = |t: &str, s: &str, r: &str| -> Condition {
        serde_json::from_value(condition(t, s, r, "m")).expect("a condition parses")
    };
    let unreg_warn = cond(SEEDED_CONDITION, "False", "FutureSeedState");
    let known_warn = cond(SEEDED_CONDITION, "False", WAITING_FOR_SEED_SOURCE_REASON);
    let unreg_fail = cond(MASS_DELETION_HELD_CONDITION, "True", "FutureHold");
    let known_fail = cond(
        MASS_DELETION_HELD_CONDITION,
        "True",
        MASS_DELETION_THRESHOLD_EXCEEDED_REASON,
    );
    let pick = |conds: Vec<Condition>| -> (u8, String) {
        let hit = first_gate(&conds, GateScope::covers_repository).expect("a gate");
        let reason = match &hit {
            GateHit::Known(_, c) | GateHit::Unregistered(_, c) => c.reason.clone(),
        };
        (hit.rank(), reason)
    };
    let all = vec![
        unreg_warn.clone(),
        known_warn.clone(),
        unreg_fail.clone(),
        known_fail.clone(),
    ];
    assert_eq!(pick(all).1, MASS_DELETION_THRESHOLD_EXCEEDED_REASON);
    let no_known_fail = vec![unreg_warn.clone(), known_warn.clone(), unreg_fail.clone()];
    assert_eq!(pick(no_known_fail), (1, "FutureHold".to_string()));
    let warns = vec![unreg_warn.clone(), known_warn];
    assert_eq!(pick(warns), (2, WAITING_FOR_SEED_SOURCE_REASON.to_string()));
    assert_eq!(pick(vec![unreg_warn]), (3, "FutureSeedState".to_string()));
}

// --- capped summaries, every object still a finding -------------------------

/// An unbounded join made one sentence out of a whole fleet. Each check says
/// how many, names the first few, and carries the rest in `objects`.
#[test]
fn many_stuck_objects_are_counted_capped_and_all_findings() {
    let snapshots: Vec<Snapshot> = (0..12)
        .map(|i| {
            let mut s = snap_at("Pending", 1, vec![mover_blocked_condition()]);
            s.metadata.name = Some(format!("nightly-{i:02}"));
            s
        })
        .collect();
    let (outcome, objects) = stuck(
        &work(snapshots, vec![]),
        std::time::Duration::from_secs(3600),
        now(),
    );
    let (what, ..) = fail_parts(&outcome);
    assert!(what.starts_with("12 blocked or stuck: "), "{what}");
    assert!(what.contains("snapshot media/nightly-04"), "{what}");
    assert!(!what.contains("nightly-05"), "{what}");
    assert!(what.ends_with("(+7 more)"), "{what}");
    assert_eq!(objects.len(), 12);
    assert!(objects.iter().any(|o| o.name == "nightly-11"));
}

#[test]
fn many_unready_repositories_are_counted_capped_and_all_findings() {
    let repos: Vec<RepoSummary> = (0..12)
        .map(|i| named_repo(&format!("nas-{i:02}"), "media", "Failed", "bucket gone"))
        .collect();
    let (outcome, objects) = repos_ready(&repos);
    let (what, ..) = fail_parts(&outcome);
    assert!(
        what.starts_with("12 repositories not Ready or blocked: "),
        "{what}"
    );
    assert!(what.contains("nas-04"), "{what}");
    assert!(!what.contains("nas-05"), "{what}");
    assert!(what.ends_with("(+7 more)"), "{what}");
    assert_eq!(objects.len(), 12);
}

#[test]
fn credential_problems_are_findings_on_the_repositories_that_need_the_secret() {
    let row = |i: usize, probe: SecretProbe| CredentialRow {
        repository: FindingTarget {
            kind: FindingKind::Repository,
            namespace: Some("media".into()),
            name: format!("nas-{i:02}"),
        },
        namespace: Some("media".into()),
        name: format!("pw-{i:02}"),
        probe,
        evidence: ConnectEvidence::None,
        fix: CREATE_SECRET_FIX,
    };
    let mut rows: Vec<CredentialRow> = (0..12).map(|i| row(i, SecretProbe::Missing)).collect();
    rows.push(row(12, SecretProbe::Unreadable("500 InternalError".into())));
    let result = credentials_outcome(&rows);
    let (what, ..) = fail_parts(&result.outcome);
    assert!(
        what.starts_with("12 missing credential Secret(s): Repository/media/nas-00: "),
        "{what}"
    );
    assert!(what.ends_with("(+7 more)"), "{what}");
    assert_eq!(result.objects.len(), 13);
    let last = result.objects.iter().find(|o| o.name == "nas-11").unwrap();
    assert_eq!(last.kind, FindingKind::Repository);
    assert_eq!(last.severity, FindingSeverity::Fail);
    assert_eq!(last.message, "secret media/pw-11 not found");
    assert!(last.fix.is_some());
    let unreadable = result.objects.iter().find(|o| o.name == "nas-12").unwrap();
    assert_eq!(unreadable.severity, FindingSeverity::Warn);
    assert_eq!(
        unreadable.message,
        "could not read secret media/pw-12: 500 InternalError"
    );

    // Unreadable alone: a capped warning, one finding each.
    let rows: Vec<CredentialRow> = (0..12)
        .map(|i| row(i, SecretProbe::Unreadable("500 InternalError".into())))
        .collect();
    let result = credentials_outcome(&rows);
    let Outcome::Warn(msg) = &result.outcome else {
        panic!("{result:?}");
    };
    assert!(msg.starts_with("could not verify 12 secret(s): "), "{msg}");
    assert!(msg.ends_with("(+7 more)"), "{msg}");
    assert_eq!(result.objects.len(), 12);
}
