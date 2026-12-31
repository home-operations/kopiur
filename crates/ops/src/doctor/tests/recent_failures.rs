use super::*;

#[test]
fn recent_failed_snapshot_fails_doctor() {
    let w = work(vec![failed_snapshot("nightly-1", 30)], vec![]);
    let (what, why, fix) = fail_parts(&check_recent_failures(
        &w,
        std::time::Duration::from_secs(24 * 3600),
        now(),
    ));
    assert!(what.contains("snapshot media/nightly-1"), "{what}");
    assert!(what.contains("kopia could not connect"), "{what}");
    assert!(why.contains("did not happen"), "{why}");
    assert!(fix.contains("kubectl kopiur logs"), "{fix}");
}

#[test]
fn old_failed_snapshot_warns_not_fails() {
    // Retained history (`failedJobsHistoryLimit` keeps these by design)
    // must not leave a healthy install permanently red.
    let w = work(vec![failed_snapshot("nightly-1", 60 * 24 * 7)], vec![]);
    let outcome = check_recent_failures(&w, std::time::Duration::from_secs(24 * 3600), now());
    let Outcome::Warn(msg) = &outcome else {
        panic!("an old failure must warn: {outcome:?}");
    };
    assert!(msg.contains("retained as history"), "{msg}");
    assert_eq!(report(vec![outcome]).exit_code(), 0);
}

/// #695: 131 retained failures produced a Warn that named five of them in
/// full and gave no hint where they came from or when they go away. The
/// sentence is now a summary that says why they are kept and how to clear
/// them; the per-object list stays in `objects`.
#[test]
fn retained_history_is_summarized_with_why_and_how_it_is_purged() {
    let mut snaps: Vec<Snapshot> = (0..12)
        .map(|i| failed_snapshot(&format!("hourly-{i}"), 60 * 24 * 21 - i * 60))
        .collect();
    let mut other = failed_snapshot("nightly-0", 60 * 24 * 20);
    other.metadata.namespace = Some("id".into());
    snaps.push(other);
    let w = work(snaps, vec![]);
    let (outcome, objects) = recent_failures(&w, std::time::Duration::from_secs(24 * 3600), now());
    let Outcome::Warn(msg) = &outcome else {
        panic!("history alone must warn: {outcome:?}");
    };
    assert!(
        msg.starts_with("13 failed object(s) retained as history, none in the last 24h"),
        "the window reads as a duration, not 86400s: {msg}"
    );
    assert!(msg.contains("by namespace: id 1; media 12"), "{msg}");
    assert!(
        msg.contains("failedJobsHistoryLimit"),
        "why they are kept: {msg}"
    );
    assert!(
        msg.contains("kubectl delete snapshot"),
        "how to clear: {msg}"
    );
    assert!(
        !msg.contains("hourly-3") && !msg.contains("kopia could not connect"),
        "no per-object dump in the sentence: {msg}"
    );
    assert_eq!(objects.len(), 13, "every object is still a finding");
    assert!(objects.iter().all(|o| o.severity == FindingSeverity::Warn));
}

/// A Warning Event on a kopiur Snapshot, last seen `minutes_ago`.
fn warning_event(name: &str, reason: &str, minutes_ago: i64) -> Event {
    serde_json::from_value(serde_json::json!({
        "metadata": { "name": format!("{name}.{reason}"), "namespace": "media",
                      "creationTimestamp": ago(minutes_ago) },
        "eventTime": (now() - chrono::Duration::minutes(minutes_ago))
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        "type": "Warning",
        "reason": reason,
        "note": format!("{reason} on {name}"),
        "regarding": { "apiVersion": kopiur_api::consts::API_VERSION,
                       "kind": "Snapshot", "namespace": "media", "name": name },
    }))
    .expect("event fixture")
}

/// Greptile on #703: the five-entry cap kept warnings in ALPHABETICAL
/// order, so with more than five distinct warnings an older `A…` reason
/// could hide the newest failure. The cap must keep the newest five, and a
/// repeated warning sorts by its LATEST occurrence.
#[test]
fn the_warnings_cap_keeps_the_newest_not_the_alphabetically_first() {
    let mut events: Vec<Event> = ["A1", "A2", "A3", "A4", "A5"]
        .iter()
        .enumerate()
        .map(|(i, r)| warning_event("old", r, 50 - i as i64))
        .collect();
    // The newest failure has the alphabetically LAST reason.
    events.push(warning_event("new", "ZNewestFailure", 1));
    // A repeat of A1, seen just now: its latest occurrence is what counts,
    // and it is listed once.
    events.push(warning_event("old", "A1", 0));
    let recent = recent_warnings(&events, now(), str::to_string);
    let lines: Vec<String> = recent.iter().map(WarningSeen::line).collect();
    assert_eq!(lines.len(), 6, "deduplicated: {lines:?}");
    assert!(lines[0].starts_with("A1 "), "newest first: {lines:?}");
    assert!(
        lines[1].starts_with("ZNewestFailure "),
        "newest first: {lines:?}"
    );
    let note = warnings_note(&lines);
    assert!(
        note.contains("ZNewestFailure"),
        "the newest warning must survive the cap: {note}"
    );
    assert!(!note.contains("A2 "), "the oldest falls off: {note}");
}

/// Greptile on #703: a retained failure that still OWNS a kopia snapshot
/// (it failed after the snapshot was written, e.g. an `afterSnapshot`
/// hook) is a real restore point. The "delete the ones you have diagnosed"
/// advice would, under the default `deletionPolicy: Delete`, destroy it.
/// The note must say so and give the way to drop only the row.
#[test]
fn retained_failures_that_own_a_backup_are_never_advised_away() {
    let mut owning = failed_snapshot("hook-failed", 60 * 24 * 7);
    owning.status.as_mut().unwrap().snapshot = Some(
        serde_json::from_value(serde_json::json!({
            "kopiaSnapshotID": "k123",
            "identity": { "username": "u", "hostname": "h", "sourcePath": "/d" },
        }))
        .expect("snapshot info fixture"),
    );
    let plain = failed_snapshot("connect-failed", 60 * 24 * 7);
    let (outcome, objects) = recent_failures(
        &work(vec![owning, plain], vec![]),
        std::time::Duration::from_secs(24 * 3600),
        now(),
    );
    let Outcome::Warn(msg) = &outcome else {
        panic!("history warns: {outcome:?}");
    };
    assert!(
        msg.contains("1 of them still own a kopia snapshot"),
        "the note names the backup-owning failures: {msg}"
    );
    assert!(
        msg.contains("deletionPolicy") && msg.contains("Retain"),
        "the note says how to keep the backup while dropping the row: {msg}"
    );
    let owning = objects.iter().find(|o| o.name == "hook-failed").unwrap();
    assert!(
        owning
            .fix
            .as_deref()
            .is_some_and(|f| f.contains("\"deletionPolicy\":\"Retain\"")),
        "the finding carries the exact patch: {:?}",
        owning.fix
    );
    let plain = objects.iter().find(|o| o.name == "connect-failed").unwrap();
    assert_eq!(
        plain.fix, None,
        "a backup-less failure needs no such warning"
    );
}

/// Every warning on a kopiur object is a finding on that object, dated by its
/// last occurrence; the event text goes through the caller's filter, and only
/// the event text does.
#[test]
fn every_recent_warning_is_a_finding_and_its_event_text_is_filtered() {
    let mut events: Vec<Event> = (0..12)
        .map(|i| warning_event(&format!("nightly-{i:02}"), "SecretMissing", i))
        .collect();
    let regarding = events[1].regarding.as_mut().unwrap();
    regarding.kind = Some("RepositoryReplication".into());
    // A kind only a newer operator has: counted and named, but not a finding.
    events[2].regarding.as_mut().unwrap().kind = Some("Teleport".into());

    let result = warnings_result(&recent_warnings(&events, now(), |_| "***".into()));
    let Outcome::Warn(msg) = &result.outcome else {
        panic!("{result:?}");
    };
    assert!(msg.starts_with("12 warning(s)"), "{msg}");
    assert!(
        msg.contains("SecretMissing media/nightly-00: ***"),
        "the reason and the name are not event text: {msg}"
    );
    assert!(!msg.contains("SecretMissing on"), "{msg}");
    assert_eq!(result.objects.len(), 11, "every known kind is a finding");
    let first = &result.objects[0];
    assert_eq!(first.kind, FindingKind::Snapshot);
    assert_eq!(first.namespace.as_deref(), Some("media"));
    assert_eq!(first.name, "nightly-00");
    assert_eq!(first.severity, FindingSeverity::Warn);
    assert_eq!(first.message, "SecretMissing: ***");
    assert_eq!(first.at, Some(now()));
    assert_eq!(result.objects[1].kind, FindingKind::RepositoryReplication);

    // The unknown kind is not lost: `-o json` still carries the whole of it.
    let json = serde_json::to_value(&result).expect("a report serializes");
    assert_eq!(
        json["otherObjects"],
        serde_json::json!([{
            "kind": "Teleport", "namespace": "media", "name": "nightly-02",
            "severity": "Warn", "message": "SecretMissing: ***",
            "at": (now() - chrono::Duration::minutes(2)),
        }])
    );
    assert!(
        json["note"]
            .as_str()
            .is_some_and(|n| n.contains("1 of these") && n.contains("Teleport")),
        "{json}"
    );

    let known = warnings_result(&recent_warnings(&events[..1], now(), str::to_string));
    let known = serde_json::to_value(&known).expect("a report serializes");
    assert_eq!((known.get("otherObjects"), known.get("note")), (None, None));

    assert!(matches!(warnings_result(&[]).outcome, Outcome::Pass));
}

#[test]
fn recent_warnings_are_capped_with_a_count_of_the_rest() {
    let many: Vec<String> = (0..12)
        .map(|i| format!("Reason ns/obj-{i}: note"))
        .collect();
    let note = warnings_note(&many);
    assert!(note.starts_with("12 warning(s)"), "{note}");
    assert!(note.contains("obj-4"), "{note}");
    assert!(!note.contains("obj-5"), "{note}");
    assert!(note.contains("(+7 more"), "{note}");
    let few = warnings_note(&many[..2]);
    assert!(!few.contains("more"), "{few}");
}

#[test]
fn a_recent_failure_reports_the_older_ones_alongside_it() {
    let w = work(
        vec![
            failed_snapshot("nightly-1", 30),
            failed_snapshot("nightly-0", 60 * 24 * 7),
        ],
        vec![],
    );
    let (what, ..) = fail_parts(&check_recent_failures(
        &w,
        std::time::Duration::from_secs(24 * 3600),
        now(),
    ));
    assert!(what.contains("nightly-1"), "{what}");
    assert!(what.contains("plus 1 older failure(s)"), "{what}");
}

#[test]
fn succeeded_work_is_not_a_failure() {
    let w = work(vec![snap_at("Succeeded", 30, vec![])], vec![]);
    assert!(matches!(
        check_recent_failures(&w, std::time::Duration::from_secs(24 * 3600), now()),
        Outcome::Pass
    ));
}

#[test]
fn a_failure_with_no_dating_information_warns_rather_than_failing_forever() {
    let s = serde_json::from_value::<Snapshot>(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": { "name": "orphan", "namespace": "media" },
        "spec": {},
        "status": { "phase": "Failed" },
    }))
    .expect("snapshot fixture");
    assert!(matches!(
        check_recent_failures(
            &work(vec![s], vec![]),
            std::time::Duration::from_secs(24 * 3600),
            now()
        ),
        Outcome::Warn(_)
    ));
}

#[test]
fn a_readonly_repository_failure_warns_instead_of_failing_doctor() {
    // The registry's severity is authoritative on the TERMINAL path too.
    // The ReadOnly writer sets `phase: Failed` in the same status patch, so
    // a repository flipped to `mode: ReadOnly` for a migration produces a
    // fresh Failed Snapshot every schedule slot. Windowing those as current
    // problems would exit 1 for the whole migration — which the row's own
    // "a green/red verdict must not hinge on it" forbids.
    let at = (now() - chrono::Duration::minutes(5)).to_rfc3339();
    let s = snapshot(
        serde_json::json!({
            "name": "nightly-1",
            "namespace": "media",
            "creationTimestamp": ago(10),
        }),
        serde_json::json!({
            "phase": "Failed",
            "conditions": [
                { "type": "Ready", "status": "False", "reason": "RepositoryReadOnly",
                  "message": "refused", "lastTransitionTime": at },
                { "type": kopiur_api::consts::REPOSITORY_WRITABLE_CONDITION,
                  "status": "False",
                  "reason": kopiur_api::consts::REPOSITORY_READ_ONLY_REASON,
                  "message": "repository nas is ReadOnly; backups are refused",
                  "lastTransitionTime": at },
            ],
        }),
    );
    let outcome = check_recent_failures(
        &work(vec![s], vec![]),
        std::time::Duration::from_secs(24 * 3600),
        now(),
    );
    let Outcome::Warn(msg) = &outcome else {
        panic!("a Warn-severity gate must explain, not fail: {outcome:?}");
    };
    assert!(
        msg.contains("explained by a deliberate configuration"),
        "{msg}"
    );
    assert!(msg.contains("RepositoryWritable=False"), "{msg}");
    assert!(msg.contains("repository nas is ReadOnly"), "{msg}");
    assert_eq!(report(vec![outcome]).exit_code(), 0);
}

#[test]
fn a_gate_explained_failure_is_listed_but_never_counted_as_recent() {
    // A genuine recent failure still fails — and the explained one is
    // listed alongside it, not swallowed and not added to the count.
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
    let w = work(vec![readonly, failed_snapshot("nightly-1", 30)], vec![]);
    let (what, ..) = fail_parts(&check_recent_failures(
        &w,
        std::time::Duration::from_secs(24 * 3600),
        now(),
    ));
    assert!(what.starts_with("1 failed in the last"), "{what}");
    assert!(what.contains("nightly-1"), "{what}");
    assert!(what.contains("ro-1"), "{what}");
}
