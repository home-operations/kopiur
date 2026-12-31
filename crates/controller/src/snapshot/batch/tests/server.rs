//! What a batch delete's per-member report means for its members and for its Job.

use super::*;
use crate::metrics::BatchJobOutcome;
use chrono::{DateTime, Utc};
use kopiur_mover::batch_delete::BatchDeleteResult;
use serde_json::json;

fn at(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000 + secs, 0).unwrap()
}

/// One of every outcome, named after it.
fn mixed() -> BatchDeleteResult {
    let member = |uid: &str, outcome: serde_json::Value| json!({ "uid": uid, "snapshotId": uid, "outcome": outcome });
    serde_json::from_value(json!({ "members": [
        member("deleted", json!("deleted")),
        member("gone", json!("gone")),
        member("refused", json!("refused")),
        member("hidden", json!("hidden")),
        member("failed", json!({ "failed": { "class": "RepositoryUnavailable" } })),
        member("notAttempted", json!("notAttempted")),
    ] }))
    .unwrap()
}

const ALL: [&str; 6] = [
    "deleted",
    "gone",
    "refused",
    "hidden",
    "failed",
    "notAttempted",
];

fn view(name: &str, members: &[&str], state: BatchJobState, report: JobReport) -> ServerJobView {
    let terminal_at = match state {
        BatchJobState::Live => None,
        BatchJobState::Succeeded | BatchJobState::Failed => Some(at(0)),
    };
    ServerJobView {
        job: BatchJobView {
            name: name.into(),
            members: members.iter().map(|m| m.to_string()).collect(),
            state,
            terminal_at,
        },
        report,
    }
}

fn uids(all: &[&str]) -> HashSet<String> {
    all.iter().map(|u| u.to_string()).collect()
}

const SETTLED: MemberVerdict = MemberVerdict::Settled { deleted: true };

fn retry(class: Option<&str>) -> MemberVerdict {
    MemberVerdict::Retry {
        class: class.map(str::to_string),
    }
}

/// The Job failed, and still settled two of its members.
#[test]
fn each_member_of_a_failed_job_gets_its_own_verdict() {
    let failed = view(
        "j",
        &ALL,
        BatchJobState::Failed,
        JobReport::Members(mixed()),
    );
    for (uid, want) in [
        ("deleted", SETTLED),
        ("gone", MemberVerdict::Settled { deleted: false }),
        ("refused", MemberVerdict::Kept(KeepReason::Refused)),
        ("hidden", MemberVerdict::Kept(KeepReason::NotVisible)),
        ("failed", retry(Some("RepositoryUnavailable"))),
        ("notAttempted", retry(None)),
    ] {
        assert_eq!(failed.verdict_on(uid), Some(want), "{uid}");
    }
    assert_eq!(failed.verdict_on("stranger"), None);
}

/// Without a report the Job speaks for all members, and one nobody can read says nothing,
/// not even when the Job succeeded.
#[test]
fn a_missing_and_an_unreadable_report() {
    let verdict = |state, report| view("j", &["a"], state, report).verdict_on("a");
    let (done, failed) = (BatchJobState::Succeeded, BatchJobState::Failed);
    assert_eq!(verdict(done, JobReport::None), Some(SETTLED));
    assert_eq!(verdict(failed, JobReport::None), Some(retry(None)));
    assert_eq!(verdict(done, JobReport::Unreadable), Some(retry(None)));
    assert_eq!(verdict(failed, JobReport::Unreadable), Some(retry(None)));
    assert_eq!(verdict(BatchJobState::Live, JobReport::None), None);
}

#[test]
fn settled_wins_over_running_wins_over_the_rest() {
    let report = || JobReport::Members(mixed());
    let old = view("old", &ALL, BatchJobState::Failed, report());
    let running = view("new", &ALL, BatchJobState::Live, JobReport::None);
    let both = [old.clone(), running];
    for uid in ["deleted", "gone"] {
        let ServerDisposition::Finished { verdict, .. } = server_disposition(uid, &both) else {
            panic!("{uid}")
        };
        assert!(matches!(verdict, MemberVerdict::Settled { .. }), "{uid}");
    }
    for uid in ["refused", "hidden", "failed", "notAttempted"] {
        assert_eq!(
            server_disposition(uid, &both),
            ServerDisposition::Live,
            "{uid}"
        );
    }
    assert_eq!(
        server_disposition("stranger", &both),
        ServerDisposition::NotAMember
    );
    // A later failure without a report does not take back what was settled.
    let later = view(
        "later",
        &["deleted"],
        BatchJobState::Failed,
        JobReport::None,
    );
    let ServerDisposition::Finished { verdict, .. } = server_disposition("deleted", &[old, later])
    else {
        panic!()
    };
    assert_eq!(verdict, SETTLED);
}

/// A new wave leaves alone what is settled, refused or hidden. Asking about a deleted
/// snapshot again could make it read as hidden.
#[test]
fn a_new_wave_takes_only_what_is_worth_another_try() {
    let old = view(
        "old",
        &ALL,
        BatchJobState::Failed,
        JobReport::Members(mixed()),
    );
    let running = view("new", &["x"], BatchJobState::Live, JobReport::None);
    assert_eq!(
        server_covered_uids(&[old, running]),
        uids(&["deleted", "gone", "refused", "hidden", "x"])
    );
}

/// What a Job settled or refused is handed over before the Job may go.
#[test]
fn a_job_goes_only_with_its_verdicts_recorded() {
    let job = view(
        "j",
        &ALL,
        BatchJobState::Failed,
        JobReport::Members(mixed()),
    );
    let holding = uids(&["deleted", "hidden", "failed"]);
    let soon = server_reap_targets(std::slice::from_ref(&job), &holding, at(59));
    assert_eq!(soon, vec![], "its members are still reading it");

    let [reap] = &server_reap_targets(std::slice::from_ref(&job), &holding, at(60))[..] else {
        panic!("one Job to reap")
    };
    assert_eq!(reap.target.name, "j");
    assert_eq!(reap.target.outcome, BatchJobOutcome::Failed);
    assert_eq!(reap.target.members, 4, "those it did not settle");
    assert_eq!(reap.at, Some(at(0)));
    assert_eq!(
        reap.record,
        BTreeMap::from([
            ("deleted".to_string(), SETTLED),
            (
                "hidden".to_string(),
                MemberVerdict::Kept(KeepReason::NotVisible)
            ),
        ])
    );

    // Nobody left to tell: at once. Still running: never.
    let drained = server_reap_targets(&[job], &uids(&[]), at(0));
    assert_eq!(drained.len(), 1);
    assert!(drained[0].record.is_empty());
    let live = view("l", &["a"], BatchJobState::Live, JobReport::None);
    assert_eq!(
        server_reap_targets(&[live], &uids(&[]), at(999_999)),
        vec![]
    );
}
